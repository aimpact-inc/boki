//! What Boki has begun by itself, and what the user has stopped.

use byok_store::StoreError;
use byok_store::runs::{Place, RowChange, RowCheck, RunStore as _, write_rows};
use serde::{Deserialize, Serialize};
use serde_json::from_str;

use super::{Intent, Stop};
use crate::board::sha256_hex;
use crate::managed::controller::{Controller, error};
use crate::rows::{MAX_CAS_RETRIES, STORE_PAGE, json_change, keys};
use crate::tasks::TaskError;

const INTENTS: &str = "boki.advance_step";
const TASK: &str = "task";
pub(super) const PROJECT: &str = "project";
pub(super) const STARTED: &str = "started";
const STOPS: &str = "boki.advance_stop";
/// Any new field, step or ground needs the next number. In 1 there was no run.
const INTENT_FORMAT: u32 = 2;
/// Any new field needs the next number.
const STOP_FORMAT: u32 = 1;

#[derive(Serialize)]
struct Row<'a, T> {
    format: u32,
    #[serde(flatten)]
    value: &'a T,
}

fn read<T: for<'a> Deserialize<'a>>(row: &str, newest: u32) -> Result<T, TaskError> {
    #[derive(Deserialize)]
    struct Format {
        format: u32,
    }
    let Format { format } = from_str(row).map_err(error)?;
    if !(1..=newest).contains(&format) {
        return Err(TaskError::NeedsNewerBoki);
    }
    from_str(row).map_err(error)
}

/// As it is stored, with its revision. None: it was never stopped.
pub(in crate::managed) type Stopped = Option<(u64, Stop)>;

impl Intent {
    /// The same check of the same task is the same intent until something new is on record. Kept for
    /// good, so it is spelled out. A run has a thread of its own instead.
    pub(super) fn request(&self) -> Result<String, TaskError> {
        let super::AutoStep::Check { check, definition } = &self.step else {
            return Err(TaskError::Refused("This can’t be done with this task now."));
        };
        let parts = (
            "advance-1",
            &self.task,
            self.record,
            ("check", &self.candidate, check, definition),
        );
        let digest = sha256_hex(&serde_json::to_vec(&parts).map_err(error)?);
        Ok(format!("check-{}", &digest[..32]))
    }

    pub(in crate::managed) fn row(&self) -> Result<RowChange, StoreError> {
        let place = |index: &str, group: &str| Place {
            index: index.into(),
            group: group.into(),
            at: self.at,
        };
        // An agent and a check don't take the turn of each other.
        let turn = match self.step {
            super::AutoStep::Run => STARTED,
            _ => PROJECT,
        };
        let places = vec![place(TASK, &self.task), place(turn, &self.project)];
        let row = Row {
            format: INTENT_FORMAT,
            value: self,
        };
        json_change(INTENTS, self.request.clone(), None, &row, places)
    }
}

impl Controller {
    /// All of a task, the oldest first.
    pub(super) async fn intents(&self, task: &str) -> Result<Vec<Intent>, TaskError> {
        let mut all = vec![];
        for key in keys(&*self.db, &self.tenant, INTENTS, TASK, task).await? {
            let row = self.db.load_row(&self.tenant, INTENTS, &key).await?;
            let Some(row) = row else { continue };
            let intent: Intent = read(&row.value, INTENT_FORMAT)?;
            all.push(Intent {
                request: key,
                ..intent
            });
        }
        Ok(all)
    }

    /// Whether Boki did this by itself.
    pub(super) async fn has_begun(&self, request: &str) -> Result<bool, TaskError> {
        let row = self.db.load_row(&self.tenant, INTENTS, request).await?;
        Ok(row.is_some())
    }

    /// When Boki last did so in a project, if that was after `since`: a check for [`PROJECT`], an
    /// agent for [`STARTED`].
    pub(super) async fn served(
        &self,
        turn: &str,
        project: &str,
        since: u64,
    ) -> Result<u64, TaskError> {
        let (mut after, mut last) = ((since, String::new()), 0);
        loop {
            let page = self.db.places(
                &self.tenant,
                INTENTS,
                turn,
                project,
                Some(&after),
                STORE_PAGE,
            );
            let page = page.await?;
            let is_last = page.len() < STORE_PAGE as usize;
            if let Some(end) = page.into_iter().next_back() {
                last = end.0;
                after = end;
            }
            if is_last {
                return Ok(last);
            }
        }
    }

    pub(in crate::managed) async fn stopped(&self, task: &str) -> Result<Stopped, TaskError> {
        let row = self.db.load_row(&self.tenant, STOPS, task).await?;
        row.map(|row| Ok((row.revision, read(&row.value, STOP_FORMAT)?)))
            .transpose()
    }

    fn stop_row(task: &str, before: Option<u64>, stop: &Stop) -> Result<RowChange, StoreError> {
        let row = Row {
            format: STOP_FORMAT,
            value: stop,
        };
        json_change(STOPS, task.to_owned(), before, &row, vec![])
    }

    /// Makes a commit fail when the user has stopped the task since. A row that is not there can't be
    /// checked, so it is made.
    pub(super) fn unless_stopped(
        task: &str,
        stopped: &Stopped,
        (checks, rows): (&mut Vec<RowCheck>, &mut Vec<RowChange>),
    ) -> Result<(), TaskError> {
        match stopped {
            Some((revision, _)) => checks.push(RowCheck {
                area: STOPS.into(),
                key: task.into(),
                revision: *revision,
            }),
            None => rows.push(Self::stop_row(task, None, &Stop::default())?),
        }
        Ok(())
    }

    /// For the commit of a check that the user has asked for: Boki may go on by itself after it. It
    /// is refused when they have stopped the task since `seen`, which was read at their press.
    pub(in crate::managed) async fn lift_stop(
        &self,
        task: &str,
        seen: &Stopped,
    ) -> Result<(Vec<RowCheck>, Vec<RowChange>), TaskError> {
        let now = self.stopped(task).await?;
        let (mut checks, mut rows) = (vec![], vec![]);
        match &now {
            Some((revision, stop)) if *stop != Stop::default() => {
                if seen.as_ref().map(|it| it.0) != Some(*revision) {
                    return Err(TaskError::Stale);
                }
                rows.push(Self::stop_row(task, Some(*revision), &Stop::default())?);
            }
            _ => Self::unless_stopped(task, &now, (&mut checks, &mut rows))?,
        }
        Ok((checks, rows))
    }

    /// Before the process is told, so that nothing begins it again in between. Each one has a
    /// revision of its own, also when it says the same: a press can have come before it.
    pub(in crate::managed) async fn remember_stop(
        &self,
        task: &str,
        stop: Stop,
    ) -> Result<(), TaskError> {
        for _ in 0..MAX_CAS_RETRIES {
            let known = self.stopped(task).await?;
            let row = Self::stop_row(task, known.map(|it| it.0), &stop)?;
            match write_rows(&*self.db, &self.tenant, vec![], vec![row]).await {
                Err(StoreError::Conflict) => {}
                done => return Ok(done?),
            }
        }
        Err(StoreError::Conflict.into())
    }
}
