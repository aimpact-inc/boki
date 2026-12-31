//! Made-up tasks in every state that their page can show. The verdicts are the real ones.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use boki_app::board::CodeWait;
use boki_app::managed::advance::{
    AutoStep, Automation, Before, Ground, Intent, Place, Queue, Snapshot, Stop, Waits,
};
use boki_app::managed::{
    Action, Checking, Limit, OnNewBase, Phase, Picture, REVIEWER, Report, Reviewing, UnkeptReview,
    Waiting, Work, WorkAction,
};
use boki_app::store::StoreBackend;
use boki_app::tasks::{
    Agent, Allowance, Answer, Basis, Brief, By, Candidate, Carried, Check, Entry, Evidence, Fact,
    Finding, GitHubBinding, Opinion, Origin, Outcome, Project, Record, Repository, ReviewProfile,
    Reviews, Round, Rules, Seat, Sender, Stage, StoredRules, Switch, Task, TaskAction, TaskCommand,
    TaskDone, TaskQuery, TaskState, TaskTotals, TaskView, decide,
};
use serde_json::{from_value, json};

use crate::{delivery, pull};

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

/// In this one Boki runs the checks by itself.
const ON: &str = "till";

fn project_of(id: &str) -> Project {
    let mut project = project();
    if id.starts_with("auto-") || matches!(id, "queue-behind" | "queue-failed") {
        project.id = ON.into();
        project.root = "/work/till".into();
        project.binding.as_mut().expect("a repository").full_name = "sample/till".into();
    }
    project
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
        local_delivery: vec!["main".into()],
        pull_requests: vec![],
        high_risk_paths: vec![],
        incremental_review: false,
        review_profiles: vec![],
        revision: 1,
    }
}

const TASKS: [(&str, &str, Option<Phase>); 52] = [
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
    ("pull-open", "Pay with a gift card", Some(Phase::Ended)),
    (
        "pull-failed",
        "Translate the return label",
        Some(Phase::Ended),
    ),
    (
        "pull-gaps",
        "把配送时间换算成顾客所在的时区，并注明夏令时",
        Some(Phase::Ended),
    ),
    (
        "pull-ready",
        "Keep the filters after a reload",
        Some(Phase::Ended),
    ),
    (
        "pull-unknown",
        "Ask for the floor of the address",
        Some(Phase::Ended),
    ),
    (
        "pull-merged",
        "Show who packed the parcel",
        Some(Phase::Ended),
    ),
    (
        "auto-runs",
        "Count the coins at the end of a day",
        Some(Phase::Ended),
    ),
    ("auto-turn", "Print the receipt twice", Some(Phase::Ended)),
    (
        "auto-access",
        "收银台断网时先记账，恢复后再同步到总账",
        Some(Phase::Ended),
    ),
    ("auto-later", "Open the drawer by key", Some(Phase::Ended)),
    ("auto-tries", "Read the scale", Some(Phase::Ended)),
    ("auto-stopped", "Round to five cents", Some(Phase::Ended)),
    ("auto-reviews", "Show the change due", Some(Phase::Ended)),
    ("auto-press", "Lock the till at night", Some(Phase::Ended)),
    ("auto-moved", "Weigh the fruit twice", Some(Phase::Ended)),
    (
        "auto-rebased",
        "打印小票时合并相同的商品",
        Some(Phase::Ended),
    ),
    ("queue-behind", "Send the day’s report by mail", None),
    ("queue-failed", "把退款单独列在日报里", Some(Phase::Failed)),
    ("queue-spent", "Colour the product groups", None),
    (
        "limited",
        "Show the price for each kilogram",
        Some(Phase::Failed),
    ),
    (
        "limited-too",
        "库存不足时在购物车里提示，并给出相近的商品",
        Some(Phase::Failed),
    ),
];

/// Those that wait for Boki to start them. The last one is in the project where it may start none.
const QUEUED: [&str; 3] = ["queue-behind", "queue-failed", "queue-spent"];

fn task(at: usize) -> Task {
    let (id, title, _) = TASKS[at];
    Task {
        id: id.into(),
        project: project_of(id).id,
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
        dependencies: match id {
            "queue-behind" => ["auto-runs".into()].into(),
            _ => Default::default(),
        },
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

/// What Boki began by itself, by check of the rules. The result of one is filed under its id.
fn intents(id: &str) -> Vec<Intent> {
    let begun: &[(usize, Ground)] = match id {
        "auto-runs" => &[
            (0, Ground::NotRun),
            (1, Ground::NotRun),
            (1, Ground::Unfinished),
        ],
        "auto-tries" => &[
            (2, Ground::NotRun),
            (2, Ground::Unfinished),
            (2, Ground::Unfinished),
        ],
        "auto-stopped" => &[(0, Ground::NotRun)],
        "auto-reviews" | "auto-moved" => &[
            (0, Ground::NotRun),
            (1, Ground::NotRun),
            (2, Ground::NotRun),
        ],
        // The last one is of the version on the new base.
        "auto-rebased" => &[
            (0, Ground::NotRun),
            (1, Ground::NotRun),
            (2, Ground::NotRun),
            (0, Ground::NotRun),
        ],
        _ => &[],
    };
    // What stands in the record before them.
    let before = if id == "auto-tries" { 3 } else { 1 };
    let begun = begun.iter().enumerate().map(|(n, (check, ground))| {
        let check = &rules("").checks[*check];
        Intent {
            task: id.into(),
            project: ON.into(),
            candidate: Some(if n == 3 { "version-2" } else { "version-1" }.into()),
            record: n as u64 + 100,
            step: AutoStep::Check {
                check: check.name.clone(),
                definition: check.definition(),
            },
            ground: *ground,
            at: now() - (9 - 2 * n as u64) * MINUTE,
            request: format!("{id}-{}", before + n),
        }
    });
    begun.collect()
}

/// Reviewers who are asked about a version together, and what those have said who are done.
fn round(id: &str, n: usize, since: Option<usize>, answers: Vec<Option<Opinion>>) -> Vec<Entry> {
    let project = project_of(id);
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
        incremental_policy: None,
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
                full_input: opinion != Opinion::Ended,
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
        reason: reason.into(),
        by: Sender::User,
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
        "moved-read" | "rebased" | "auto-moved" | "auto-rebased" => {
            let passes = Opinion::Passes { remarks: vec![] };
            let mut all = vec![made(1), passed(1, 0), passed(1, 1), passed(1, 2)];
            all.extend(round(id, 1, None, vec![Some(passes)]));
            if id.ends_with("rebased") {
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
                if id == "rebased" {
                    all.push(passed(2, 0));
                }
            }
            all
        }
        "moved" | "conflict" | "cant" | "there" | "reviews" | "other" | "auto-reviews" => {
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
        "rules" | "auto-turn" | "auto-access" | "auto-later" | "auto-press" => vec![made(1)],
        "auto-runs" => {
            let long = "It took longer than its time limit.";
            let unfinished = result(1, 1, Outcome::Unfinished, long);
            vec![made(1), passed(1, 0), unfinished]
        }
        "auto-tries" => {
            let killed = "Something ended it before it was done.";
            let ended = || result(1, 2, Outcome::Unfinished, killed);
            vec![
                made(1),
                passed(1, 0),
                passed(1, 1),
                ended(),
                ended(),
                ended(),
            ]
        }
        "auto-stopped" => {
            let stopped = "It was stopped before it was done.";
            vec![made(1), result(1, 0, Outcome::Unfinished, stopped)]
        }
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
                project: project_of(id),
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
        project: project_of(id),
        rules: rules_of(id),
        record,
    };
    let tip = match id {
        "moved" | "moved-read" | "conflict" | "cant" | "there" | "rebased" | "auto-moved"
        | "auto-rebased" => MOVED.repeat(20),
        _ => BASE.into(),
    };
    let on_new_base = match id {
        "moved" => Some(OnNewBase::Fits {
            same: false,
            reviews: 0,
        }),
        "moved-read" | "auto-moved" => Some(OnNewBase::Fits {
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
    let running = match id {
        "checking" => Some(("version-2", 1)),
        "auto-runs" => Some(("version-1", 1)),
        "auto-rebased" => Some(("version-2", 0)),
        _ => None,
    };
    let checking = running.map(|(candidate, check)| Checking {
        candidate: candidate.into(),
        check: rules("").checks[check].name.clone(),
        since: now() - 2 * MINUTE,
    });
    let intents = intents(id);
    let on = basis.project.id == ON && ON_NOW.with(|on| on.get().on);
    let stop = Stop {
        candidate: Some("version-1".into()),
        run: None,
    };
    let before = match id {
        "queue-behind" => vec![Before {
            title: "Count the coins at the end of a day".into(),
            is_gone: false,
        }],
        _ => vec![],
    };
    let starts = STARTS.with_borrow(|all| all[&basis.project.id].clone());
    let queued = QUEUED_NOW.with_borrow(|all| Switch {
        on: all.iter().any(|it| it == id),
        revision: 1,
    });
    let snapshot = Snapshot {
        basis: &basis,
        verdict: &verdict,
        phase: match id {
            id if id.starts_with("queue-") => {
                TASKS.iter().find(|it| it.0 == id).and_then(|it| it.2)
            }
            _ => Some(Phase::Ended),
        },
        on,
        queue: queued.on.then_some(Queue {
            left: starts.left,
            before: &before,
            has_room: true,
        }),
        fixes: None,
        asked: false,
        reading: false,
        paused: PAUSED.with(|it| it.get().on),
        stop: (id == "auto-stopped").then_some(&stop),
        thread: None,
        place: match id {
            "auto-runs" => Place::Boki {
                request: "auto-runs-3".into(),
            },
            "auto-rebased" => Place::Boki {
                request: "auto-rebased-4".into(),
            },
            "auto-turn" | "auto-press" => Place::Other,
            _ => Place::Free,
        },
        intents: Some(&intents),
        ready: id != "auto-access",
        not_before: match id {
            "auto-later" => now() + 24 * 60 * MINUTE,
            "queue-failed" => now() + 5 * MINUTE,
            _ => 0,
        },
        now: now(),
    };
    let automatic = Automation {
        on,
        next: boki_app::managed::advance::next(&snapshot),
        failed: (id == "queue-failed")
            .then(|| "The local delivery branch is behind GitHub. Update it first.".to_owned()),
        has_room: true,
        queued,
        starts,
        before,
        begun: intents.clone(),
    };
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
        automatic,
        checks_wait: (id == "auto-press").then_some(Waits::Turn),
        basis,
        verdict,
        checking,
        seats_held: match &reviewing {
            Some(_) => (0..3).map(|at| format!("review-1-{at}")).collect(),
            None => vec![],
        },
        reviewing,
        checks_refused: None,
        unkept: None,
        unkept_reviews,
        handover,
        pull: pull::work(id, now()),
        on_new_base,
        rebased: id.ends_with("rebased").then(|| {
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

thread_local! {
    static SHOP_ON: Cell<Switch> = const { Cell::new(Switch { on: false, revision: 0 }) };
    static ON_NOW: Cell<Switch> = const { Cell::new(Switch { on: true, revision: 1 }) };
    static PAUSED: Cell<Switch> = const { Cell::new(Switch { on: false, revision: 0 }) };
    static CHIEF_ON: Cell<Switch> = const { Cell::new(Switch { on: false, revision: 0 }) };
    static STARTS: RefCell<BTreeMap<String, Allowance>> = RefCell::new(BTreeMap::from([
        ("shop".into(), Allowance::default()),
        (ON.into(), Allowance {
            left: 3,
            service: Some(ReviewProfile { name: "work".into(), hash: "gallery-work".into() }),
            fixes: true,
            revision: 1,
        }),
    ]));
    static QUEUED_NOW: RefCell<Vec<String>> = RefCell::new(QUEUED.map(Into::into).into());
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
            projects: vec![project(), project_of("auto-runs")],
            automatic: BTreeMap::from([
                ("shop".into(), SHOP_ON.with(Cell::get)),
                (ON.into(), ON_NOW.with(Cell::get)),
            ]),
            pause: PAUSED.with(Cell::get),
            chief: BTreeMap::from([("shop".into(), CHIEF_ON.with(Cell::get))]),
            starts: STARTS.with_borrow(Clone::clone),
            queued: QUEUED_NOW.with_borrow(|all| all.iter().cloned().collect()),
            tasks: (0..TASKS.len()).map(task).collect(),
            phases: phases.collect(),
            stages,
            active: vec![],
            approval_owners: Default::default(),
            projects_needing_verification: Default::default(),
            next: None,
            totals: TaskTotals {
                todo: 10,
                working: 10,
                review: 12,
                done: 2,
                ..TaskTotals::default()
            },
            newer_projects: vec![],
            newer_tasks: vec![],
            other_runs: vec![],
        }));
    }

    fn waiting_code_tasks(&self, answer: Answer<Vec<Waiting>>) {
        let limit = |hours: u64| {
            Some(Limit {
                service: ReviewProfile {
                    name: "work".into(),
                    hash: "gallery-work".into(),
                },
                scope: "account".into(),
                resets_at: now() + hours * 60 * 60 * 1000,
            })
        };
        let week = limit(60);
        let all = [
            ("failed", CodeWait::Failed, None),
            ("limited", CodeWait::Failed, limit(2)),
            ("conflict", CodeWait::Failed, week),
            ("limited-too", CodeWait::Failed, limit(2)),
            ("queue-failed", CodeWait::Failed, limit(2)),
            ("unknown", CodeWait::StateUnknown, None),
        ];
        let all = all.map(|(id, why, limit)| Waiting {
            task: (0..TASKS.len()).map(task).find(|it| it.id == id).unwrap(),
            root: project_of(id).root,
            why,
            limit,
        });
        let _ = answer.send(Ok(all.into()));
    }

    fn manage(&self, id: String, _: u64, _: Action, answer: Answer<Option<Report>>) {
        let at = TASKS.iter().position(|it| it.0 == id).expect("a task");
        let _ = answer.send(Ok(report(at)));
    }

    fn work(&self, id: String, _: WorkAction, answer: Answer<Work>) {
        let _ = answer.send(Ok(work(&id)));
    }

    fn screenshot(&self, _: String, _: Option<String>, _: bool, answer: Answer<Option<Picture>>) {
        let _ = answer.send(Ok(None));
    }

    fn task_command(&self, command: TaskCommand, answer: Answer<TaskDone>) {
        let done = |id: String, revision| TaskDone {
            id,
            revision,
            created: false,
        };
        let (switch, now) = match command.action {
            TaskAction::AllowStarts { project, allow, .. } => {
                let revision = STARTS.with_borrow_mut(|all| {
                    let known = all.entry(project.clone()).or_default();
                    *known = Allowance {
                        left: allow.as_ref().map_or(0, |it| it.count),
                        fixes: allow.as_ref().is_some_and(|it| it.fixes),
                        service: allow.map(|it| it.service),
                        revision: known.revision + 1,
                    };
                    known.revision
                });
                let _ = answer.send(Ok(done(project, revision)));
                return;
            }
            TaskAction::Queue { task, on, .. } => {
                QUEUED_NOW.with_borrow_mut(|all| {
                    all.retain(|it| *it != task);
                    if on.is_some() {
                        all.push(task.clone());
                    }
                });
                let _ = answer.send(Ok(done(task, 1)));
                return;
            }
            TaskAction::Automatic { project, on, .. } if project == ON => (&ON_NOW, on.is_some()),
            TaskAction::Automatic { on, .. } => (&SHOP_ON, on.is_some()),
            TaskAction::TellChief { on, .. } => (&CHIEF_ON, on.is_some()),
            TaskAction::PauseAll { on, .. } => (&PAUSED, on),
            _ => return,
        };
        let revision = switch.with(|it| {
            let revision = it.get().revision + 1;
            it.set(Switch { on: now, revision });
            revision
        });
        let _ = answer.send(Ok(done(String::new(), revision)));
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
