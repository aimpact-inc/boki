use super::Phase;
use super::{OTHER_SERVICE, controller::Controller, owns};
use crate::execution::{self, Launch};
use crate::tasks::ReviewProfile;
use async_trait::async_trait;
use byok_bot_collaboration::views::Known;
use byok_device::admission::TaskAdmission;
use byok_device::executions::{Declined, Refusal, Work};
use byok_device::providers::Providers;
use byok_device::workspaces::{Admission, HomeUse, Place};
use byok_kernel::device::Offer;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::MutexGuard;

pub(crate) struct ProjectAdmission {
    pub inner: TaskAdmission,
    pub controller: Arc<Controller>,
    pub worker: Option<PathBuf>,
    pub providers: Arc<Providers>,
}

impl ProjectAdmission {
    /// Whether the agent gets exactly the service that the user has allowed. Its name can lead
    /// elsewhere since the run was made.
    fn is_allowed(&self, only: &ReviewProfile, work: &Work) -> bool {
        let Ok(all) = self.providers.list() else {
            return false;
        };
        let mut all = all.into_iter().flatten();
        all.any(|it| {
            it.binding.profile_ref.as_str() == only.name
                && it.binding.profile_hash.as_str() == only.hash
                && work.launch.provider.as_ref() == Some(&it.provider)
        })
    }
}

fn refused(reason: impl ToString) -> Declined {
    Declined::Unable(Refusal {
        reason: reason.to_string(),
        cause: None,
        code: None,
        retryable: false,
    })
}

#[async_trait]
impl Admission for ProjectAdmission {
    async fn home_use(&self, content: &str) -> Result<HomeUse, Declined> {
        self.inner.home_use(content).await
    }

    async fn admit(&self, offer: &Offer, content: &str, place: &Place) -> Result<Work, Declined> {
        let c = &self.controller;
        let located = c
            .views
            .locate(&c.tenant, &c.owner, Known::Attempt(&offer.attempt))
            .await
            .map_err(refused)?;
        let thread = located.thread.as_str();
        if !owns(thread) {
            return self.inner.admit(offer, content, place).await;
        }
        let worker = self
            .worker
            .as_ref()
            .ok_or_else(|| refused("No packaged Worker."))?;
        let _guard = c.gate.lock().await;
        let turns = c.turns(&located.thread).await.map_err(refused)?;
        if turns.first().is_none_or(|own| own.turn.id != located.turn) {
            return Err(refused("Only the task itself is worked on here."));
        }
        let mut run = c.by_thread(thread).await.map_err(refused)?;
        if place.reads.is_none() || run.report.phase != Phase::Preparing || run.launch.is_some() {
            return Err(refused("This attempt does not hold the checkout."));
        }
        let socket = c.verify_launch(&run).await.map_err(refused)?;
        let launch = Launch {
            socket,
            core_id: run.core.clone(),
            task: run.task.clone(),
            attempt: offer.attempt.to_string(),
            checkout: PathBuf::from(&run.report.checkout),
        };
        // Only the execution gets a different cwd and file root. The original Device home
        // continues to own memory, scratch, reader leases and session bookkeeping.
        let mut scope = place.clone();
        scope.home = launch.checkout.clone();
        let mut work = self.inner.admit(offer, content, &scope).await?;
        if let Some(only) = &run.service
            && !self.is_allowed(only, &work)
        {
            return Err(refused(OTHER_SERVICE));
        }
        execution::bind(&mut work, &launch, worker, c.clone(), thread).map_err(refused)?;
        run.set(Phase::Running, "Starting the Worker");
        c.save(&mut run, None).await.map_err(refused)?;
        Ok(work)
    }
}

impl Controller {
    /// For [`Self::dispatch`].
    pub(crate) async fn turn(&self) -> MutexGuard<'_, ()> {
        self.gate.lock().await
    }

    /// Only a confirmed refusal clears the intent. A timeout, invalid response or crash
    /// after the write still requires a lookup on the original core before reuse.
    pub(crate) async fn dispatch(
        &self,
        _turn: MutexGuard<'_, ()>,
        thread: &str,
        launch: &Launch,
        send: impl Future<Output = Result<execution::Receipt, byok_runtime::OpenError>> + Send,
    ) -> Result<execution::Receipt, byok_runtime::OpenError> {
        use byok_runtime::{OpenError, StillRunning};
        let failed = |e: crate::tasks::TaskError| OpenError::Failed(e.to_string());
        let mut run = self.by_thread(thread).await.map_err(failed)?;
        if run.report.phase != Phase::Running
            || run.launch.is_some()
            || run.task != launch.task
            || run.core != launch.core_id
            || launch.checkout != std::path::Path::new(&run.report.checkout)
        {
            return Err(OpenError::Failed(
                "The original attempt no longer holds this checkout.".into(),
            ));
        }
        run.launch = Some(launch.clone());
        self.save(&mut run, None).await.map_err(failed)?;
        let result = send.await;
        match &result {
            Ok(receipt) => {
                run.receipt = Some(receipt.clone());
                run.report.terminal = Some(receipt.address.clone());
            }
            Err(OpenError::Failed(_)) => run.launch = None,
            Err(_) => return result,
        }
        self.save(&mut run, None)
            .await
            .map_err(|e| StillRunning(e.to_string()))?;
        result
    }
}
