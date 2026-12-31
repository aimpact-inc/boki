//! What waits for the user in Code, from the rows of this computer alone.

use crate::board::{CodeForChief, CodeWait, CodeWaits};
use crate::tasks::{
    Basis, CheckGap, CodeAccess, Missing, Stage, Task, TaskError, TaskState, decide,
};

use super::advance::{Idle, Next};
use super::controller::{Controller, error};
use super::judge::Tips;
use super::{Limit, Phase, Waiting};
use byok_bot_collaboration::ThreadId;
use byok_host::runs::Runs;

/// A service says in how many seconds its limit resets, and each run adds that to its own clock. So
/// the runs that the same limit has stopped are this close, and other limits hardly ever.
const SAME_RESET_MS: u64 = 60_000;

/// Gives those that the same limit keeps from going on the first of their times.
fn join_limits(all: &mut [Waiting]) {
    let mut limits: Vec<_> = all.iter_mut().filter_map(|it| it.limit.as_mut()).collect();
    limits.sort_by_key(|limit| limit.resets_at);
    let mut firsts: Vec<Limit> = vec![];
    for limit in limits {
        let same = firsts.iter().find(|first| {
            first.service == limit.service
                && first.scope == limit.scope
                && limit.resets_at - first.resets_at <= SAME_RESET_MS
        });
        match same {
            Some(first) => limit.resets_at = first.resets_at,
            None => firsts.push(limit.clone()),
        }
    }
}

impl Controller {
    /// For the Chief. None: the user lets it hear about no project. While `hc` or GitHub is away nobody
    /// can tell: the user can't get at the switch then either.
    pub(crate) async fn waits_for_chief(
        &self,
        runs: &Runs,
        until: tokio::time::Instant,
    ) -> Result<Option<CodeForChief>, TaskError> {
        let (tasks, newer, consents) = self.tasks.for_chief().await?;
        if consents.is_empty() {
            return Ok(None);
        }
        let waits = async {
            if !self.reachable().await {
                return None;
            }
            let all = self.waits_of(tasks, newer, runs).await.ok()?;
            let is_away = matches!(self.access(), CodeAccess::Unavailable(_));
            (!is_away).then_some(all)
        };
        let waits = tokio::time::timeout_at(until, waits).await;
        Ok(Some(CodeForChief {
            waits: waits.ok().flatten(),
            consents,
        }))
    }

    /// For the Inbox of Code, of the projects that `hc` and GitHub are there for. Approvals have a row
    /// of their own there, and what only needs a decision is on the board.
    pub(crate) async fn waiting(&self, runs: &Runs) -> Result<Vec<Waiting>, TaskError> {
        // As it is known: to look asks GitHub nothing.
        let ready = match self.access() {
            CodeAccess::Ready(ready) => ready,
            CodeAccess::Checking => self.tasks.dependencies().readable().await?,
            CodeAccess::Unavailable(why) => return Err(why.into()),
        };
        let (mut all, mut tips) = (vec![], Tips::new());
        for (task, root) in self.tasks.of_account(&ready).await? {
            if let Some((_, why @ (CodeWait::StateUnknown | CodeWait::Failed))) =
                self.wait_of(&task, runs, &mut tips).await?
            {
                let limit = match why {
                    CodeWait::Failed => self.load(&task.id).await?.and_then(|run| run.limit),
                    _ => None,
                };
                all.push(Waiting {
                    task,
                    root,
                    why,
                    limit,
                });
            }
        }
        join_limits(&mut all);
        self.tasks.dependencies().still_current(&ready)?;
        Ok(all)
    }

    async fn waits_of(
        &self,
        tasks: Vec<Task>,
        newer: Vec<String>,
        runs: &Runs,
    ) -> Result<CodeWaits, TaskError> {
        let (mut all, mut tips) = (CodeWaits::new(), Tips::new());
        for id in newer {
            all.insert(format!("{id}/newer"), CodeWait::StateUnknown);
        }
        for task in tasks {
            if let Some((what, kind)) = self.wait_of(&task, runs, &mut tips).await? {
                all.insert(format!("{}/{what}", task.id), kind);
            }
        }
        Ok(all)
    }

    /// The first thing that this task waits for the user with, and what tells it from the next one.
    async fn wait_of(
        &self,
        task: &Task,
        runs: &Runs,
        tips: &mut Tips,
    ) -> Result<Option<(String, CodeWait)>, TaskError> {
        if task.state == TaskState::Cancelled {
            return Ok(None);
        }
        let run = match self.load(&task.id).await {
            Err(TaskError::OtherBoki) => return Ok(Some(("run".into(), CodeWait::StateUnknown))),
            run => run?,
        };
        if let Some(run) = &run {
            let generation = run.report.generation;
            match run.report.phase {
                Phase::Uncertain => {
                    let what = format!("unknown-{generation}");
                    return Ok(Some((what, CodeWait::StateUnknown)));
                }
                Phase::Failed | Phase::Held => {
                    return Ok(Some((format!("failed-{generation}"), CodeWait::Failed)));
                }
                Phase::Running => {
                    let thread = ThreadId::new(run.report.thread.as_str()).map_err(error)?;
                    let seen = self.views.thread(&self.tenant, &self.owner, &thread).await;
                    let seen = seen.map_err(error)?.thread;
                    let Some(running) = seen.running() else {
                        return Ok(None);
                    };
                    let ask = runs.pending_approval(&self.tenant, &running.run).await;
                    return Ok(ask.map_err(error)?.map(|ask| {
                        let what = format!("approval-{}-{}", ask.attempt, ask.approval_id);
                        (what, CodeWait::NeedsApproval)
                    }));
                }
                Phase::Preparing | Phase::Stopping | Phase::Collecting => return Ok(None),
                Phase::Stopped | Phase::Ended => {}
            }
        }
        let basis = match self.tasks.basis(&task.id).await {
            Err(TaskError::NeedsNewerBoki) => {
                return Ok(Some(("newer".into(), CodeWait::StateUnknown)));
            }
            basis => basis?,
        };
        self.wait_of_version(&basis, tips).await
    }

    async fn wait_of_version(
        &self,
        basis: &Basis,
        tips: &mut Tips,
    ) -> Result<Option<(String, CodeWait)>, TaskError> {
        if !basis.record.unread.is_empty() {
            return Ok(Some(("record".into(), CodeWait::StateUnknown)));
        }
        let facts = self.facts_at(basis, self.tip_in(basis, tips).await).await?;
        let verdict = decide(&basis.record, &facts);
        let Some(version) = &verdict.candidate else {
            return Ok((verdict.stage == Stage::Blocked)
                .then(|| ("blocked".into(), CodeWait::NeedsDecision)));
        };
        if verdict.missing.contains(&Missing::TargetUnknown) {
            return Ok(Some((
                format!("target-{}", version.id),
                CodeWait::StateUnknown,
            )));
        }
        let has_failed = |it: &Missing| matches!(it, Missing::Check { why, .. } if matches!(why, CheckGap::Failed { .. }));
        let kind = match verdict.stage {
            Stage::ToAccept | Stage::ToDeliver | Stage::Blocked => CodeWait::NeedsDecision,
            Stage::Verifying | Stage::InReview if verdict.missing.iter().any(has_failed) => {
                let automatic = self.automation(basis, &verdict).await?;
                let is_held = matches!(
                    automatic.next,
                    Next::NeedsYou(..)
                        | Next::Nothing(Idle::Off | Idle::AllPaused | Idle::TaskPaused)
                );
                // What runs or waits can also be another check, and then nobody puts this right.
                if automatic.starts.fixes && automatic.starts.left > 0 && !is_held {
                    return Ok(None);
                }
                CodeWait::Failed
            }
            _ => return Ok(None),
        };
        let what = match kind {
            CodeWait::Failed => "checks".to_owned(),
            _ => format!("{:?}", verdict.stage),
        };
        Ok(Some((format!("{what}-{}", version.id), kind)))
    }
}
