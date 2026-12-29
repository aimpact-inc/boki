//! What the records that Boki keeps as extension rows of `byok-store` have in common.

use byok_store::StoreError;
use byok_store::runs::{Place, RowChange};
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
