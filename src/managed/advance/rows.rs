//! What Boki has begun by itself, and what the user has stopped.

use byok_store::StoreError;
use byok_store::runs::{Place, RowChange, RowCheck, RunStore as _, write_rows};
use serde::{Deserialize, Serialize};
use serde_json::from_str;

use super::Intent;
use crate::board::sha256_hex;
use crate::managed::controller::{Controller, error};
use crate::rows::{MAX_CAS_RETRIES, STORE_PAGE, json_change, keys};
use crate::tasks::TaskError;

const INTENTS: &str = "boki.advance_step";
const TASK: &str = "task";
const PROJECT: &str = "project";
const STOPS: &str = "boki.advance_stop";
/// Of both kinds of rows. Any new field or step needs the next number.
const FORMAT: u32 = 1;

#[derive(Serialize)]
struct Row<'a, T> {
    format: u32,
    #[serde(flatten)]
    value: &'a T,
}

fn read<T: for<'a> Deserialize<'a>>(row: &str) -> Result<T, TaskError> {
    #[derive(Deserialize)]
    struct Format {
        format: u32,
    }
    let Format { format } = from_str(row).map_err(error)?;
    if format != FORMAT {
        return Err(TaskError::NeedsNewerBoki);
    }
    from_str(row).map_err(error)
}

/// The last thing that the user stopped of a task. It counts for the version that it names, or for
/// the one that this run makes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::managed) struct Stop {
    pub candidate: Option<String>,
    pub run: Option<String>,
}

/// As it is stored. None: it was never stopped.
pub(super) type Stopped = Option<(u64, Stop)>;

impl Intent {
    /// The same step of the same task is the same intent until something new is on record. Kept for
    /// good, so it is spelled out.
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

    pub(super) fn row(&self) -> Result<RowChange, StoreError> {
        let place = |index: &str, group: &str| Place {
            index: index.into(),
            group: group.into(),
            at: self.at,
        };
        let places = vec![place(TASK, &self.task), place(PROJECT, &self.project)];
        let row = Row {
            format: FORMAT,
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
            let intent: Intent = read(&row.value)?;
            all.push(Intent {
                request: key,
                ..intent
            });
        }
        Ok(all)
    }

    /// When Boki last began something by itself in a project, if that was after `since`.
    pub(super) async fn served(&self, project: &str, since: u64) -> Result<u64, TaskError> {
        let (mut after, mut last) = ((since, String::new()), 0);
        loop {
            let page = self.db.places(
                &self.tenant,
                INTENTS,
                PROJECT,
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

    pub(super) async fn stopped(&self, task: &str) -> Result<Stopped, TaskError> {
        let row = self.db.load_row(&self.tenant, STOPS, task).await?;
        row.map(|row| Ok((row.revision, read(&row.value)?)))
            .transpose()
    }

    fn stop_row(task: &str, before: Option<u64>, stop: &Stop) -> Result<RowChange, StoreError> {
        let row = Row {
            format: FORMAT,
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

    /// Before the process is told, so that nothing begins it again in between.
    pub(in crate::managed) async fn remember_stop(
        &self,
        task: &str,
        stop: Stop,
    ) -> Result<(), TaskError> {
        for _ in 0..MAX_CAS_RETRIES {
            let known = self.stopped(task).await?;
            // Nothing to lift.
            if known
                .as_ref()
                .map_or(stop == Stop::default(), |it| it.1 == stop)
            {
                return Ok(());
            }
            let row = Self::stop_row(task, known.map(|it| it.0), &stop)?;
            match write_rows(&*self.db, &self.tenant, vec![], vec![row]).await {
                Err(StoreError::Conflict) => {}
                done => return Ok(done?),
            }
        }
        Err(StoreError::Conflict.into())
    }
}
