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
    results: InMemoryResults,
}

impl CodeResults {
    pub fn new(db: Arc<SqliteStore>) -> Self {
        Self {
            db,
            results: InMemoryResults::default(),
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
        self.keep_model(tenant, attempt, digest, payload).await?;
        self.results.keep(tenant, attempt, digest, payload).await
    }
}

impl CodeResults {
    async fn keep_model(
        &self,
        tenant: &TenantId,
        attempt: &AttemptId,
        digest: &Digest,
        payload: &str,
    ) -> Result<(), Failure> {
        let owners = keys(&*self.db, tenant, AREA, "attempt", attempt.as_str()).await?;
        if owners.len() != 1 {
            return Ok(());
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
        if usage.steps_truncated.is_some() {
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

#[tokio::test]
async fn managed_completions_keep_the_payload_with_or_without_a_model() {
    use byok_store::runs::Place;
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(SqliteStore::open(&dir.path().join("results.sqlite")).unwrap());
    let results = CodeResults::new(db.clone());
    let tenant = TenantId::new("test").unwrap();
    for (index, model) in [None, Some("served")].into_iter().enumerate() {
        let attempt = AttemptId::new(format!("attempt-{index}")).unwrap();
        let place = Place {
            index: "attempt".into(),
            group: attempt.as_str().into(),
            at: 0,
        };
        let row = json_change(AREA, format!("run-{index}"), None, &(), vec![place]).unwrap();
        write_rows(&*db, &tenant, vec![], vec![row]).await.unwrap();
        let mut payload = serde_json::json!({
            "executor": {"id":"pi"}, "summary":"completed work", "sessionRef":"session"
        });
        if let Some(id) = model {
            payload["usage"] = serde_json::json!({
                "runtime":"pi", "model":id, "clientVersion":"0.1.5",
                "reportedAt":"2026-01-02T00:05:00.000Z"
            });
        }
        let body = payload.to_string();
        let digest = Digest::new(format!(
            "sha256:{}",
            crate::board::sha256_hex(body.as_bytes())
        ))
        .unwrap();
        results
            .keep(&tenant, &attempt, &digest, &body)
            .await
            .unwrap();
        assert_eq!(results.results.len(), index + 1);
        let receipt = db
            .load_row(&tenant, MODELS, &key(&attempt, &digest))
            .await
            .unwrap();
        assert_eq!(receipt.is_some(), model.is_some());
    }
}
