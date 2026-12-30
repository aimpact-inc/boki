//! What the records that Boki keeps as extension rows of `byok-store` have in common.

use byok_kernel::TenantId;
use byok_store::StoreError;
use byok_store::runs::{Place, RowChange, RunStore};
use serde::Serialize;

pub(crate) const STORE_PAGE: u32 = 256;
/// How often a decision is taken again after another writer won the race for its rows.
pub(crate) const MAX_CAS_RETRIES: usize = 16;

pub(crate) fn json_change<T: Serialize>(
    area: &str,
    key: String,
    expected: Option<u64>,
    value: &T,
    places: Vec<Place>,
) -> Result<RowChange, StoreError> {
    let body = serde_json::to_string(value).map_err(|error| StoreError::Backend(error.into()))?;
    Ok(RowChange {
        area: area.into(),
        key,
        expected,
        body,
        places,
        wake: None,
    })
}

/// The keys of all rows in one group of an index, in order.
pub(crate) async fn keys(
    store: &dyn RunStore,
    tenant: &TenantId,
    area: &str,
    index: &str,
    group: &str,
) -> Result<Vec<String>, StoreError> {
    let mut keys = Vec::new();
    let mut last = None;
    loop {
        let page = store
            .places(tenant, area, index, group, last.as_ref(), STORE_PAGE)
            .await?;
        let done = page.len() < STORE_PAGE as usize;
        last = page.last().cloned();
        keys.extend(page.into_iter().map(|(_, key)| key));
        if done {
            return Ok(keys);
        }
    }
}
