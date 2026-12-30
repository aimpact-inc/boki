//! Made-up merges, in every state that the page of a task can show.

use boki_app::delivery::{
    Aim, Blocked, BranchNow, Change, Delivery, FolderNow, Keep, Kind, Outcome, Place, Preview,
    Repository, Unclear, Verdict,
};
use boki_app::managed::{Handover, Leftover};
use boki_app::tasks::{Acceptance, Delivered, Entry, Facts, Reviews, Rules, Task};

const BASE: &str = "3f1c9a7e52d04b8896aa1c5f0e7d2b4c6a8f9013";
/// The target of the task with the lapsed acceptance.
pub const LONG: &str = "feature/2417-returns-of-every-shop-in-the-monthly-report-for-accounting";
const CANDIDATE: &str = "1b7e2d91c4f05a63d8e1f2a7b9c0d4e5f6a78123";

pub const HANDED: [&str; 18] = [
    "accept",
    "dirty",
    "waits",
    "merge",
    "has-it",
    "lapsed",
    "merging",
    "broke-off",
    "unknown",
    "merged",
    "behind",
    "own-filter",
    "pull-open",
    "pull-failed",
    "pull-gaps",
    "pull-ready",
    "pull-unknown",
    "pull-merged",
];

/// Those that went the whole way, with a reviewer.
pub const REVIEWED: [&str; 2] = ["accept", "merged"];

/// No review for the others, so that a passed version can be accepted.
pub fn rules(id: &str, rules: Rules) -> Rules {
    if REVIEWED.contains(&id) {
        return rules;
    }
    Rules {
        reviews: Some(Reviews::Waived {
            ground: "One person works on this".into(),
        }),
        ..rules
    }
}

pub fn accepted(id: &str, facts: &Facts) -> Option<Entry> {
    let policy = match id {
        "accept" | "dirty" | "waits" | "own-filter" => return None,
        "lapsed" => String::new(),
        _ => facts.policy.as_ref()?.fingerprint(),
    };
    Some(Entry::Accepted(Acceptance {
        candidate: "version-1".into(),
        policy,
        brief: facts.brief(),
    }))
}

pub fn delivered(id: &str) -> Delivered {
    match id {
        "merged" | "behind" | "pull-merged" => Delivered::Yes,
        "merging" | "unknown" | "pull-unknown" => Delivered::Unsettled,
        _ => Delivered::No,
    }
}

fn place() -> Place {
    Place {
        folder: "/Users/sample/work/shop".into(),
        linked: false,
    }
}

fn preview(verdict: Verdict) -> Preview {
    Preview {
        verdict,
        branch: "main".into(),
        now: Some(BASE.into()),
        place: Some(place()),
        change: Some(Change {
            commits: 1,
            files: 6,
            added_lines: 128,
            removed_lines: 41,
            binary_files: 0,
        }),
        skips_hook: false,
        files: vec![],
        file_count: 0,
    }
}

fn delivery(task: &str, outcome: Outcome, at: u64) -> Delivery {
    Delivery {
        request: "merge-1".into(),
        kind: Kind::LocalFastForward,
        task: task.into(),
        acceptance: "accept-1".into(),
        repository: Repository {
            host: "github.com".into(),
            id: 12,
        },
        aim: Aim {
            root: "/Users/sample/work/shop".into(),
            common_dir: "/Users/sample/work/shop/.git".into(),
            target: "refs/heads/main".into(),
            expected: BASE.into(),
            candidate: CANDIDATE.into(),
        },
        place: Some(place()),
        checkout: None,
        outcome,
        created_at: at,
        settled_at: Some(at),
        running: false,
    }
}

pub fn handover(id: &str, other: &Task, now: u64) -> Handover {
    let last = |outcome| Some(delivery(id, outcome, now - 4 * 60_000));
    let mut it = Handover::default();
    match id {
        "accept" => it.preview = Some(preview(Verdict::Ready)),
        "dirty" => {
            it.preview = Some(Preview {
                files: vec!["src/invoice.rs".into(), "templates/invoice.html".into()],
                file_count: 9,
                ..preview(Verdict::Blocked(Blocked::Dirty))
            });
        }
        "own-filter" => it.preview = Some(preview(Verdict::Blocked(Blocked::Filter))),
        "waits" => {
            it.waits_for = Some(Box::new(other.clone()));
            it.preview = Some(preview(Verdict::Ready));
        }
        "merge" => {
            it.preview = Some(Preview {
                place: None,
                skips_hook: true,
                ..preview(Verdict::Ready)
            });
        }
        "has-it" => it.preview = Some(preview(Verdict::UpToDate)),
        "lapsed" => {
            it.preview = Some(Preview {
                branch: LONG.into(),
                ..preview(Verdict::Ready)
            });
        }
        "merging" => {
            it.merging = true;
            it.last = last(Outcome::Unknown {
                why: Unclear::NotLooked,
            });
        }
        "broke-off" => {
            it.last = last(Outcome::NotDelivered {
                branch: BranchNow::Expected,
                folder: FolderNow::Candidate,
            });
            it.preview = Some(Preview {
                files: vec!["src/invoice.rs".into()],
                file_count: 1,
                ..preview(Verdict::Blocked(Blocked::Dirty))
            });
        }
        "unknown" => {
            it.last = last(Outcome::Unknown {
                why: Unclear::Locked,
            });
        }
        "merged" => {
            it.last = last(Outcome::Delivered {
                folder: FolderNow::Candidate,
                found: false,
            });
            it.leftover = Some(Leftover::Removed);
        }
        "behind" => {
            it.last = last(Outcome::Delivered {
                folder: FolderNow::Expected,
                found: true,
            });
            it.leftover = Some(Leftover::Kept {
                folder: "/Users/sample/Library/Application Support/Boki/worktrees/code-17".into(),
                reasons: vec![Keep::InUse, Keep::Ignored],
            });
        }
        id if id.starts_with("pull-") => {}
        id => panic!("no merge of {id}"),
    }
    it
}
