//! Boki's side of [`byok_remote::PhoneBridge`]: only the methods of [`crate::contract`] come in, and only
//! what [`crate::sanitize`] lets through goes out.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use byok_remote::{Access, AdmittedCall, ForPhone, PhoneBridge};
use byok_wire::direct_channel::PhoneId;
use serde_json::{Value, json};

use crate::contract::{PhoneRemoteMethod, validate_phone_call};
use crate::sanitize::{sanitize_bridge_event, sanitize_call_result};

/// Why the host did not do a call that it allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteRpcError {
    pub code: &'static str,
    pub setup_hint: Option<&'static str>,
}

impl RemoteRpcError {
    pub const fn new(code: &'static str) -> Self {
        Self {
            code,
            setup_hint: None,
        }
    }
}

pub type RemoteRpcResult = Result<Value, RemoteRpcError>;

/// Does the calls. Its results are raw: [`BokiPhones`] makes them fit for a phone.
pub trait RemoteBridgeHandler: Send + Sync + 'static {
    fn call<'a>(
        &'a self,
        phone_id: &'a PhoneId,
        method: PhoneRemoteMethod,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = RemoteRpcResult> + Send + 'a>>;
}

/// What a paired phone may do with Boki.
pub struct BokiPhones(pub Arc<dyn RemoteBridgeHandler>);

impl std::fmt::Debug for BokiPhones {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BokiPhones").finish_non_exhaustive()
    }
}

impl PhoneBridge for BokiPhones {
    fn admit(
        &self,
        phone_id: &PhoneId,
        method: &str,
        params: Value,
    ) -> Result<AdmittedCall, ForPhone> {
        let method = validate_phone_call(method, &params).map_err(|refusal| {
            let mut answer = json!({
                "ok": false,
                "code": refusal.code(),
                "message": refusal.to_string(),
            });
            if let Some(hint) = refusal.setup_hint() {
                answer["setupHint"] = json!(hint);
            }
            ForPhone(answer)
        })?;
        let handler = Arc::clone(&self.0);
        let phone_id = *phone_id;
        Ok(AdmittedCall {
            access: if method.requires_commit_fence() {
                Access::Write
            } else {
                Access::Read
            },
            run: Box::pin(async move {
                let result = handler.call(&phone_id, method, params).await;
                ForPhone(sanitize_call_result(
                    method,
                    result.map_err(|error| (error.code, error.setup_hint)),
                ))
            }),
        })
    }

    fn event(&self, event: &Value) -> Option<ForPhone> {
        sanitize_bridge_event(event).map(ForPhone)
    }
}
