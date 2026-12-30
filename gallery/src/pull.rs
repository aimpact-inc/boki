//! Made-up pull requests, in the states that the page of a task can show.

use boki_app::managed::{Failed, Pending, Pull, PullWork};
use boki_app::tasks::{Gap, Method, PullSeen, PullStatus, Repository};

const COMMIT: &str = "1b7e2d91c4f05a63d8e1f2a7b9c0d4e5f6a78123";

pub fn work(id: &str, now: u64) -> Option<PullWork> {
    let mut work = PullWork::default();
    let mut pull = Pull {
        repository: Repository {
            host: "github.com".into(),
            id: 12,
        },
        full_name: "sample/shop".into(),
        branch: "boki/01hf3k9q2m7x".into(),
        base: "main".into(),
        acceptance: "accept-1".into(),
        candidate: "version-1".into(),
        commit: COMMIT.into(),
        placed: Some(COMMIT.into()),
        pending: None,
        failed: None,
        seen: None,
    };
    let seen = |status, gaps| {
        Some(PullSeen {
            number: 482,
            status,
            head: COMMIT.into(),
            base: "main".into(),
            method: Method::Squash,
            checks: if id == "pull-ready" { 12 } else { 3 },
            gaps,
            merge_commit: None,
            at: now - 3 * 60_000,
        })
    };
    match id {
        "pull-open" => {
            work.may_open = true;
            return Some(work);
        }
        "pull-failed" => {
            work.may_open = true;
            pull.failed = Some(Failed::NotPushed);
        }
        "pull-gaps" => {
            let names = ["build (macos-15, aarch64)", "Tests / integration"];
            let gaps = vec![
                Gap::ChecksFailed {
                    names: names.map(Into::into).into(),
                },
                Gap::ChecksPending {
                    names: vec!["Lint".into()],
                },
                Gap::ReviewRequired,
                Gap::Unresolved { count: 3 },
            ];
            pull.seen = seen(PullStatus::Open, gaps);
        }
        "pull-ready" => {
            work.may_merge = true;
            pull.seen = seen(PullStatus::Open, vec![]);
        }
        "pull-unknown" => {
            pull.pending = Some(Pending::Merge { at: now });
            pull.seen = seen(PullStatus::Open, vec![]);
        }
        "pull-merged" => pull.seen = seen(PullStatus::Merged, vec![]),
        _ => return None,
    }
    work.last = Some(pull);
    Some(work)
}
