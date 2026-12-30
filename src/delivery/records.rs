use std::sync::Arc;

use byok_kernel::TenantId;
use byok_store::runs::{Place as Index, RowChange, RowCheck, RunStore as _, write_rows};
use byok_store::{SqliteStore, StoreError, Versioned};
use serde::de::DeserializeOwned;

use super::*;
use crate::board::sha256_hex;
use crate::rows::{MAX_CAS_RETRIES, json_change, keys};

const DELIVERIES: &str = "boki.delivery";
const TARGETS: &str = "boki.delivery_target";
const CLEANUPS: &str = "boki.checkout_cleanup";

const ACCEPTANCE: &str = "acceptance";
const UNSETTLED: &str = "unsettled";

/// The format of the rows that this build writes, and the newest one that it reads. Any new field
/// or state needs the next number, and so does a new value of any enum in them.
const FORMAT: u32 = 1;

#[derive(Deserialize)]
struct Format {
    format: u32,
}

#[derive(Serialize)]
struct Row<'a, T> {
    format: u32,
    #[serde(flatten)]
    value: &'a T,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    /// The digest of the [`Order`] as the caller gave it.
    input: String,
    delivery: Delivery,
}

/// Who may write to a branch.
#[derive(Default, Serialize, Deserialize)]
struct Turn {
    /// The unsettled delivery to it.
    request: Option<String>,
}

pub(super) enum Claim {
    /// This request was made before.
    Known(Delivery),
    /// Saved just now, and the only unsettled one to its branch.
    New(Delivery),
}

pub(super) struct Records {
    store: Arc<SqliteStore>,
    tenant: TenantId,
}

impl Records {
    pub fn new(store: Arc<SqliteStore>, tenant: TenantId) -> Self {
        Self { store, tenant }
    }

    /// What was made of a request before. `input` is from [`digest`].
    pub async fn known(
        &self,
        request: &str,
        input: &str,
    ) -> Result<Option<Delivery>, DeliveryError> {
        match self.load::<Saved>(DELIVERIES, request).await? {
            Some(known) if known.value.input != input => Err(DeliveryError::RequestReused),
            known => Ok(known.map(|known| known.value.delivery)),
        }
    }

    /// The caller read the rows of `checks` to decide on this delivery.
    pub async fn claim(
        &self,
        order: &Order,
        input: &str,
        checks: &[RowCheck],
        now: u64,
    ) -> Result<Claim, DeliveryError> {
        let turn_key = turn_key(&order.aim)?;
        for _ in 0..MAX_CAS_RETRIES {
            let turn = self.load::<Turn>(TARGETS, &turn_key).await?;
            // After the turn: the same request may have taken it a moment ago.
            if let Some(known) = self.known(&order.request, input).await? {
                return Ok(Claim::Known(known));
            }
            // The receipt will replace it, so a row that can't be read has to stop this now.
            if let Some(checkout) = &order.checkout {
                self.cleanup(&checkout.id).await?;
            }
            let (turn, revision) =
                turn.map_or_else(Default::default, |turn| (turn.value, Some(turn.revision)));
            if let Some(request) = turn.request {
                let request = Some(request);
                return Err(DeliveryError::Busy { request });
            }
            let delivery = Delivery {
                request: order.request.clone(),
                kind: Kind::LocalFastForward,
                task: order.task.clone(),
                acceptance: order.acceptance.clone(),
                repository: order.repository.clone(),
                aim: order.aim.clone(),
                place: order.place.clone(),
                checkout: order.checkout.clone(),
                outcome: Outcome::Unknown {
                    why: Unclear::NotLooked,
                },
                created_at: now,
                settled_at: None,
                running: false,
            };
            let turn = Turn {
                request: Some(order.request.clone()),
            };
            let rows = vec![
                delivery_row(input, &delivery, None)?,
                row(TARGETS, &turn_key, revision, &turn, vec![])?,
            ];
            if self.write(checks.to_vec(), rows).await? {
                return Ok(Claim::New(delivery));
            }
            for check in checks {
                let row = self.store.load_row(&self.tenant, &check.area, &check.key);
                if row.await?.map(|row| row.revision) != Some(check.revision) {
                    return Err(DeliveryError::AcceptanceChanged);
                }
            }
        }
        Err(StoreError::Conflict.into())
    }

    /// The unsettled delivery to the same branch.
    pub async fn open(&self, aim: &Aim) -> Result<Option<String>, DeliveryError> {
        let turn = self.load::<Turn>(TARGETS, &turn_key(aim)?).await?;
        Ok(turn.and_then(|turn| turn.value.request))
    }

    /// The outcome, the turn of the next delivery and what is left to clean up, in one commit. The
    /// first settled outcome stays. [`Outcome::Unknown`] only gets its new reason.
    pub async fn settle(
        &self,
        request: &str,
        outcome: Outcome,
        now: u64,
    ) -> Result<Delivery, DeliveryError> {
        for _ in 0..MAX_CAS_RETRIES {
            let saved = self.load::<Saved>(DELIVERIES, request).await?;
            let Versioned { revision, value } = saved.ok_or(DeliveryError::NoDelivery)?;
            let Saved {
                input,
                mut delivery,
            } = value;
            if delivery.outcome.is_settled() || delivery.outcome == outcome {
                return Ok(delivery);
            }
            delivery.outcome = outcome;
            if !outcome.is_settled() {
                let row = delivery_row(&input, &delivery, Some(revision))?;
                if self.write(vec![], vec![row]).await? {
                    return Ok(delivery);
                }
                continue;
            }
            delivery.settled_at = Some(now);
            let mut rows = vec![delivery_row(&input, &delivery, Some(revision))?];
            let turn_key = turn_key(&delivery.aim)?;
            if let Some(turn) = self.load::<Turn>(TARGETS, &turn_key).await?
                && turn.value.request.as_deref() == Some(request)
            {
                let free = Turn::default();
                rows.push(row(TARGETS, &turn_key, Some(turn.revision), &free, vec![])?);
            }
            if let (Outcome::Delivered { .. }, Some(checkout)) = (outcome, &delivery.checkout) {
                let before = self.load::<Cleanup>(CLEANUPS, &checkout.id).await?;
                let left = Cleanup {
                    checkout: checkout.clone(),
                    root: delivery.aim.root.clone(),
                    common_dir: delivery.aim.common_dir.clone(),
                    candidate: delivery.aim.candidate.clone(),
                    request: request.into(),
                    reasons: vec![Keep::NotChecked],
                    looked_at: now,
                };
                let before = before.map(|row| row.revision);
                rows.push(row(CLEANUPS, &checkout.id, before, &left, vec![])?);
            }
            if self.write(vec![], rows).await? {
                return Ok(delivery);
            }
        }
        Err(StoreError::Conflict.into())
    }

    pub async fn delivery(&self, request: &str) -> Result<Option<Delivery>, DeliveryError> {
        let saved = self.load::<Saved>(DELIVERIES, request).await?;
        Ok(saved.map(|row| row.value.delivery))
    }

    pub async fn unsettled(&self) -> Result<Listed, DeliveryError> {
        self.list(UNSETTLED, "").await
    }

    pub async fn of(&self, acceptance: &str) -> Result<Listed, DeliveryError> {
        self.list(ACCEPTANCE, acceptance).await
    }

    pub async fn cleanup(&self, checkout: &str) -> Result<Option<Cleanup>, DeliveryError> {
        let row = self.load::<Cleanup>(CLEANUPS, checkout).await?;
        Ok(row.map(|row| row.value))
    }

    /// Saves what was found for `known`, unless a later delivery replaced it. Returns what is saved.
    pub async fn looked(&self, known: &Cleanup, found: Cleanup) -> Result<Cleanup, DeliveryError> {
        let id = &known.checkout.id;
        for _ in 0..MAX_CAS_RETRIES {
            let saved = self.load::<Cleanup>(CLEANUPS, id).await?;
            let Versioned { revision, value } = saved.ok_or(DeliveryError::NoDelivery)?;
            if value.request != known.request {
                return Ok(value);
            }
            let rows = vec![row(CLEANUPS, id, Some(revision), &found, vec![])?];
            if self.write(vec![], rows).await? {
                return Ok(found);
            }
        }
        Err(StoreError::Conflict.into())
    }

    async fn list(&self, index: &str, group: &str) -> Result<Listed, DeliveryError> {
        let mut listed = Listed::default();
        for key in keys(&*self.store, &self.tenant, DELIVERIES, index, group).await? {
            match self.delivery(&key).await {
                Ok(delivery) => listed.deliveries.extend(delivery),
                Err(DeliveryError::NeedsNewerBoki) => listed.newer.push(key),
                Err(DeliveryError::Damaged) => listed.damaged.push(key),
                Err(error) => return Err(error),
            }
        }
        Ok(listed)
    }

    /// False: another writer was faster, and nothing is written.
    async fn write(
        &self,
        checks: Vec<RowCheck>,
        rows: Vec<RowChange>,
    ) -> Result<bool, DeliveryError> {
        match write_rows(&*self.store, &self.tenant, checks, rows).await {
            Ok(()) => Ok(true),
            Err(StoreError::Conflict) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    async fn load<T: DeserializeOwned>(
        &self,
        area: &str,
        key: &str,
    ) -> Result<Option<Versioned<T>>, DeliveryError> {
        let Some(row) = self.store.load_row(&self.tenant, area, key).await? else {
            return Ok(None);
        };
        let damaged = |_| DeliveryError::Damaged;
        let Format { format } = serde_json::from_str(&row.value).map_err(damaged)?;
        if format > FORMAT {
            return Err(DeliveryError::NeedsNewerBoki);
        }
        Ok(Some(Versioned {
            revision: row.revision,
            value: serde_json::from_str(&row.value).map_err(damaged)?,
        }))
    }
}

fn delivery_row(
    input: &str,
    delivery: &Delivery,
    expected: Option<u64>,
) -> Result<RowChange, StoreError> {
    let index = |index: &str, group: &str| Index {
        index: index.into(),
        group: group.into(),
        at: delivery.created_at,
    };
    let mut places = vec![index(ACCEPTANCE, &delivery.acceptance)];
    if !delivery.outcome.is_settled() {
        places.push(index(UNSETTLED, ""));
    }
    let saved = Saved {
        input: input.into(),
        delivery: delivery.clone(),
    };
    row(DELIVERIES, &delivery.request, expected, &saved, places)
}

fn row<T: Serialize>(
    area: &str,
    key: &str,
    expected: Option<u64>,
    value: &T,
    places: Vec<Index>,
) -> Result<RowChange, StoreError> {
    let format = FORMAT;
    json_change(area, key.into(), expected, &Row { format, value }, places)
}

fn turn_key(aim: &Aim) -> Result<String, StoreError> {
    digest(&(&aim.common_dir, &aim.target))
}

pub(super) fn digest<T: Serialize>(value: &T) -> Result<String, StoreError> {
    let bytes = serde_json::to_vec(value).map_err(|error| StoreError::Backend(error.into()))?;
    Ok(sha256_hex(&bytes))
}
