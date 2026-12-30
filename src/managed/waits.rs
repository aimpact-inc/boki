//! What waits for the user in Code, from the rows of this computer alone.

use crate::board::{CodeWait, CodeWaits};
use crate::tasks::{
    Basis, CheckGap, CodeAccess, Missing, Stage, Task, TaskError, TaskState, decide,
};

use super::Phase;
use super::advance::{Idle, Next};
use super::controller::{Controller, error};
use byok_bot_collaboration::ThreadId;
use byok_host::runs::Runs;

impl Controller {
    /// For the Chief. None: the user lets it hear about no project. An error: nobody can tell now,
    /// also while `hc` or GitHub is away, when the user can't get at the switch either.
    pub(crate) async fn waits_for_chief(
        &self,
        runs: &Runs,
    ) -> Result<Option<CodeWaits>, TaskError> {
        let (tasks, newer, consents) = self.tasks.for_chief().await?;
        if consents.is_empty() {
            return Ok(None);
        }
        if let CodeAccess::Unavailable(why) = self.access() {
            return Err(why.into());
        }
        let mut all = CodeWaits::new();
        for id in newer {
            all.insert(format!("{id}/newer"), CodeWait::StateUnknown);
        }
        for task in tasks {
            if let Some((what, kind)) = self.wait_of(&task, runs).await? {
                all.insert(format!("{}/{what}", task.id), kind);
            }
        }
        // The user can have taken it back, or moved a project, while this looked around.
        let (.., still) = self.tasks.for_chief().await?;
        Ok((still == consents).then_some(all))
    }

    /// The first thing that this task waits for the user with, and what tells it from the next one.
    async fn wait_of(
        &self,
        task: &Task,
        runs: &Runs,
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
        self.wait_of_version(&basis).await
    }

    async fn wait_of_version(
        &self,
        basis: &Basis,
    ) -> Result<Option<(String, CodeWait)>, TaskError> {
        if !basis.record.unread.is_empty() {
            return Ok(Some(("record".into(), CodeWait::StateUnknown)));
        }
        let facts = self.facts_at(basis, self.local_tip(basis).await).await?;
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
                if automatic.starts.fixes && !is_held {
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
