//! Model evidence for managed work. The Host calls Results::keep before committing the
//! attempt, so a stored receipt alone never proves that this was the accepted answer.

use std::sync::Arc;

use async_trait::async_trait;
use byok_host::http::{Failure, Results};
use byok_kernel::{AttemptId, Digest, TenantId, attempt::Outcome};
use byok_runtime::ResponseModel;
use byok_store::{
    AttemptStore, SqliteStore, StoreError,
    runs::{RunStore as _, write_rows},
};
use byok_wire::v9::{MessageType, Payload, terminal::Complete};
use serde::{Deserialize, Serialize};

use super::controller::{AREA, Controller, Run};
use crate::bridge::InMemoryResults;
use crate::rows::{json_change, keys};
use crate::tasks::TaskError;

const MODELS: &str = "boki.code_response_model";

#[derive(Serialize, Deserialize)]
struct Receipt {
    format: u32,
    model: ResponseModel,
}

fn key(attempt: &AttemptId, result: &Digest) -> String {
    crate::board::sha256_hex(
        &serde_json::to_vec(&(attempt.as_str(), result.as_str())).expect("two strings"),
    )
}

pub(crate) struct CodeResults {
    db: Arc<SqliteStore>,
    other: InMemoryResults,
}

impl CodeResults {
    pub fn new(db: Arc<SqliteStore>) -> Self {
        Self {
            db,
            other: InMemoryResults::default(),
        }
    }
}

#[async_trait]
impl Results for CodeResults {
    async fn keep(
        &self,
        tenant: &TenantId,
        attempt: &AttemptId,
        digest: &Digest,
        payload: &str,
    ) -> Result<(), Failure> {
        let owners = keys(&*self.db, tenant, AREA, "attempt", attempt.as_str()).await?;
        if owners.is_empty() {
            return self.other.keep(tenant, attempt, digest, payload).await;
        }
        let Payload::TaskComplete(completion) =
            Payload::decode(MessageType::TaskComplete, payload)?
        else {
            return Ok(());
        };
        let Complete::Plain(completion) = &*completion else {
            return Ok(());
        };
        let Some(usage) = &completion.usage else {
            return Ok(());
        };
        let Some(id) = &usage.model else {
            return Ok(());
        };
        if owners.len() != 1 || usage.steps_truncated.is_some() {
            return Ok(());
        }
        let Ok(model) = ResponseModel::try_from(id.as_str().to_owned()) else {
            return Ok(());
        };
        let name = key(attempt, digest);
        let row = json_change(
            MODELS,
            name.clone(),
            None,
            &Receipt { format: 1, model },
            vec![],
        )?;
        match write_rows(&*self.db, tenant, vec![], vec![row]).await {
            Ok(_) => Ok(()),
            Err(StoreError::Conflict) => {
                // The same terminal payload can be delivered again after a lost reply.
                if self.db.load_row(tenant, MODELS, &name).await?.is_some() {
                    Ok(())
                } else {
                    Err(StoreError::Conflict.into())
                }
            }
            Err(other) => Err(other.into()),
        }
    }
}

impl Controller {
    pub(super) async fn response_model(&self, run: &Run) -> Result<Option<String>, TaskError> {
        let Some(launch) = &run.launch else {
            return Ok(None);
        };
        let attempt = AttemptId::new(launch.attempt.clone()).map_err(super::controller::error)?;
        let Some(saved) = AttemptStore::load(&*self.db, &self.tenant, &attempt).await? else {
            return Ok(None);
        };
        let Some(Outcome::Completed { result }) = saved.value.outcome() else {
            return Ok(None);
        };
        let Some(row) = self
            .db
            .load_row(&self.tenant, MODELS, &key(&attempt, result))
            .await?
        else {
            return Ok(None);
        };
        let receipt: Receipt =
            serde_json::from_str(&row.value).map_err(|_| TaskError::OtherBoki)?;
        if receipt.format != 1 {
            return Err(TaskError::OtherBoki);
        }
        Ok(Some(receipt.model.as_str().to_owned()))
    }
}
