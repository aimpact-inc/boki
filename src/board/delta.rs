use super::*;
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeltaPriority {
    NeedsYou,
    FailedBlocked,
    Queried,
    Delivered,
    Routine,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BbsDeltaCandidate {
    pub topic_id: String,
    pub title: String,
    pub status: TopicStatus,
    pub lead_bot_id: BotId,
    pub changed_seq: u64,
    pub summary: String,
    pub archived: bool,
    pub has_needs_you: bool,
    pub has_failed_or_blocked: bool,
    pub has_important_delivery: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeltaBudget {
    pub max_tokens: usize,
    pub max_bytes: usize,
}

impl Default for DeltaBudget {
    fn default() -> Self {
        Self {
            max_tokens: MAX_DELTA_TOKENS,
            max_bytes: MAX_DELTA_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BbsDeltaItem {
    pub topic_id: String,
    pub priority: DeltaPriority,
    pub status: TopicStatus,
    pub lead_bot_id: BotId,
    pub changed_seq: u64,
    pub summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct OmittedSummary {
    pub total: usize,
    pub by_priority: BTreeMap<DeltaPriority, usize>,
    pub topic_ids: Vec<String>,
    pub topic_ids_truncated: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BbsDeltaPage {
    pub kind: String,
    pub snapshot_seq: u64,
    pub since_seq: u64,
    pub page: u32,
    pub items: Vec<BbsDeltaItem>,
    pub omitted: OmittedSummary,
}

/// Conservative deterministic token estimator (zero network/model dependency).
pub fn estimate_tokens_conservative(text: &str) -> usize {
    let mut ascii_bytes = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    ascii_bytes
        .div_ceil(3)
        .saturating_add(non_ascii_chars.saturating_mul(2))
}

/// Truncates `text` to at most `max_bytes` UTF-8 bytes without splitting any Unicode scalar value.
pub fn truncate_utf8_chars(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn classify_delta_candidate(
    candidate: &BbsDeltaCandidate,
    since_seq: u64,
    queried: &BTreeSet<String>,
) -> Option<DeltaPriority> {
    if candidate.has_needs_you || candidate.status == TopicStatus::NeedsYou {
        return Some(DeltaPriority::NeedsYou);
    }
    if candidate.has_failed_or_blocked
        || matches!(candidate.status, TopicStatus::Failed | TopicStatus::Blocked)
    {
        return Some(DeltaPriority::FailedBlocked);
    }
    if queried.contains(&candidate.topic_id) {
        return Some(DeltaPriority::Queried);
    }
    if candidate.changed_seq <= since_seq {
        return None;
    }
    if candidate.has_important_delivery {
        return Some(DeltaPriority::Delivered);
    }
    Some(DeltaPriority::Routine)
}

fn page_fits(page: &BbsDeltaPage, budget: DeltaBudget) -> bool {
    let rendered = render_trailing_data_block(page);
    rendered.len() <= budget.max_bytes
        && estimate_tokens_conservative(&rendered) <= budget.max_tokens
}

fn build_omitted(
    remaining: &[BbsDeltaItem],
    snapshot_seq: u64,
    snapshot_ref: &str,
    next_page: u32,
) -> OmittedSummary {
    let mut by_priority: BTreeMap<DeltaPriority, usize> = BTreeMap::new();
    for item in remaining {
        *by_priority.entry(item.priority).or_insert(0) += 1;
    }
    let topic_ids: Vec<String> = remaining
        .iter()
        .take(OMITTED_TOPIC_IDS_LIMIT)
        .map(|item| item.topic_id.clone())
        .collect();
    let topic_ids_truncated = remaining.len().saturating_sub(topic_ids.len());
    let cursor = (!remaining.is_empty()).then(|| {
        encode_cursor(&SnapshotOmittedCursor {
            snapshot_ref: snapshot_ref.to_owned(),
            snapshot_seq,
            page: next_page,
            offset: 0,
        })
    });
    OmittedSummary {
        total: remaining.len(),
        by_priority,
        topic_ids,
        topic_ids_truncated,
        cursor,
    }
}

/// Deterministic zero-polling BBS delta builder obeying both `max_tokens` and `max_bytes`.
///
/// Never splits an item across pages. If one item alone exceeds the full page budget, emits a
/// bounded reference carrying `topic_id`, `priority`, `status`, `lead_bot_id`, and `changed_seq`
/// so the caller can fetch the full entry via `bbs_inspect`.
pub fn build_bbs_delta(
    since_seq: u64,
    snapshot_seq: u64,
    snapshot_ref: &str,
    candidates: &[BbsDeltaCandidate],
    queried_topics: &BTreeSet<String>,
    budget: DeltaBudget,
) -> Vec<BbsDeltaPage> {
    let mut ranked: Vec<BbsDeltaItem> = candidates
        .iter()
        .filter_map(|candidate| {
            let priority = classify_delta_candidate(candidate, since_seq, queried_topics)?;
            Some(BbsDeltaItem {
                topic_id: candidate.topic_id.clone(),
                priority,
                status: candidate.status,
                lead_bot_id: candidate.lead_bot_id.clone(),
                changed_seq: candidate.changed_seq,
                summary: candidate.summary.clone(),
            })
        })
        .collect();
    ranked.sort_by(|left, right| {
        left.priority
            .cmp(&right.priority)
            .then_with(|| left.changed_seq.cmp(&right.changed_seq))
            .then_with(|| left.topic_id.cmp(&right.topic_id))
    });
    if ranked.is_empty() {
        return Vec::new();
    }

    let mut pages = Vec::new();
    let mut start = 0usize;
    let mut page_idx = 0u32;
    while start < ranked.len() {
        let mut items = Vec::new();
        let mut end = start;
        while end < ranked.len() {
            let mut candidate_items = items.clone();
            candidate_items.push(ranked[end].clone());
            let probe = BbsDeltaPage {
                kind: "bbs_delta".into(),
                snapshot_seq,
                since_seq,
                page: page_idx,
                items: candidate_items,
                omitted: build_omitted(
                    &ranked[end + 1..],
                    snapshot_seq,
                    snapshot_ref,
                    page_idx + 1,
                ),
            };
            if page_fits(&probe, budget) {
                items.push(ranked[end].clone());
                end += 1;
            } else {
                break;
            }
        }
        if items.is_empty() {
            let mut compact = ranked[start].clone();
            compact.summary = OVERSIZED_SUMMARY_PLACEHOLDER.into();
            let probe = BbsDeltaPage {
                kind: "bbs_delta".into(),
                snapshot_seq,
                since_seq,
                page: page_idx,
                items: vec![compact.clone()],
                omitted: build_omitted(
                    &ranked[start + 1..],
                    snapshot_seq,
                    snapshot_ref,
                    page_idx + 1,
                ),
            };
            if !page_fits(&probe, budget) {
                compact.summary.clear();
            }
            items.push(compact);
            end = start + 1;
        }
        pages.push(BbsDeltaPage {
            kind: "bbs_delta".into(),
            snapshot_seq,
            since_seq,
            page: page_idx,
            items,
            omitted: build_omitted(&ranked[end..], snapshot_seq, snapshot_ref, page_idx + 1),
        });
        start = end;
        page_idx = page_idx.saturating_add(1);
    }
    pages
}

/// Renders one delta page as a trailing untrusted data block appended AFTER the user's original
/// `Message.text`, keeping `introduction`, `Opening::digest`, tool defs, and archived `Message.text`
/// byte-for-byte unchanged (`I12`).
pub fn render_trailing_data_block(page: &BbsDeltaPage) -> String {
    let payload = serde_json::to_string(page).unwrap_or_else(|_| "{}".into());
    format!(
        "<bbs_delta>\n{DATA_BOUNDARY_NOTICE}\nTopic Lead reports are in items[].summary. For a direct status question, quote the relevant result briefly. Inspect a topic only for missing evidence.\n{payload}\n</bbs_delta>"
    )
}

/// Appends the trailing delta block to the model-bound turn input without mutating `message_text`.
pub fn append_delta_after_message(message_text: &str, page: Option<&BbsDeltaPage>) -> String {
    match page {
        None => message_text.to_owned(),
        Some(page) => format!("{message_text}\n\n{}", render_trailing_data_block(page)),
    }
}

/// Immutable snapshot persisted when a Chief delta spans one or more pages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedBbsSnapshot {
    pub snapshot_ref: String,
    pub tenant: TenantId,
    pub scope: BoardScope,
    pub chief_bot_id: BotId,
    pub assignment_revision: u64,
    pub since_seq: u64,
    pub snapshot_seq: u64,
    pub pages: Vec<BbsDeltaPage>,
}

/// Pending snapshot watermark state held on [`ChiefCursor`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingSnapshot {
    pub snapshot_seq: u64,
    pub since_seq: u64,
    pub snapshot_ref: String,
    pub next_page: u32,
    pub total_pages: u32,
    pub in_flight_turn_id: Option<TurnId>,
    pub in_flight_page: Option<u32>,
    pub assignment_revision: u64,
}

/// Monotonic Chief observation cursor keyed by `(tenant, scope, chief_bot_id)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChiefCursor {
    pub tenant: TenantId,
    pub scope: BoardScope,
    pub chief_bot_id: BotId,
    /// Upper bound of the latest snapshot whose pages were ALL confirmed delivered.
    pub observed_seq: u64,
    pub pending: Option<PendingSnapshot>,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChiefCursorError {
    #[error("chief assignment revision does not match cursor")]
    AssignmentChanged,
    #[error("no pending snapshot is waiting for confirmation")]
    NoPendingSnapshot,
    #[error("another turn already owns the pending snapshot page")]
    PageAlreadyInFlight,
    #[error("turn does not match the in-flight snapshot page")]
    TurnMismatch,
}

impl ChiefCursor {
    pub fn new(tenant: TenantId, scope: BoardScope, chief_bot_id: BotId) -> Self {
        Self {
            tenant,
            scope,
            chief_bot_id,
            observed_seq: 0,
            pending: None,
            revision: 0,
        }
    }

    pub fn key(&self) -> String {
        chief_cursor_key(&self.scope, &self.chief_bot_id)
    }

    /// Starts tracking a newly frozen snapshot; empty snapshots (`total_pages == 0`) return `None`.
    pub fn begin_snapshot(
        &self,
        snapshot_seq: u64,
        snapshot_ref: String,
        total_pages: u32,
        assignment_revision: u64,
    ) -> Option<Self> {
        if total_pages == 0 || self.pending.is_some() {
            return None;
        }
        Some(Self {
            pending: Some(PendingSnapshot {
                snapshot_seq,
                since_seq: self.observed_seq,
                snapshot_ref,
                next_page: 0,
                total_pages,
                in_flight_turn_id: None,
                in_flight_page: None,
                assignment_revision,
            }),
            revision: self.revision.saturating_add(1),
            ..self.clone()
        })
    }

    /// Binds `turn_id` to `pending.next_page` (or keeps the binding when retrying the same turn).
    pub fn bind_page_turn(
        &self,
        turn_id: &TurnId,
        assignment_revision: u64,
    ) -> Result<(Self, u32), ChiefCursorError> {
        let Some(pending) = &self.pending else {
            return Err(ChiefCursorError::NoPendingSnapshot);
        };
        if pending.assignment_revision != assignment_revision {
            return Err(ChiefCursorError::AssignmentChanged);
        }
        if let Some(in_flight) = &pending.in_flight_turn_id {
            if in_flight != turn_id {
                return Err(ChiefCursorError::PageAlreadyInFlight);
            }
            return Ok((
                self.clone(),
                pending.in_flight_page.unwrap_or(pending.next_page),
            ));
        }
        let page = pending.next_page;
        let mut next = self.clone();
        next.pending = Some(PendingSnapshot {
            in_flight_turn_id: Some(turn_id.clone()),
            in_flight_page: Some(page),
            ..pending.clone()
        });
        next.revision = self.revision.saturating_add(1);
        Ok((next, page))
    }

    /// Confirms delivery of the in-flight page. Advances `observed_seq` to `snapshot_seq` ONLY
    /// after the final page is confirmed; never reads a live `latest_seq`.
    pub fn confirm_page_delivered(
        &self,
        turn_id: &TurnId,
        assignment_revision: u64,
    ) -> Result<Self, ChiefCursorError> {
        let Some(pending) = &self.pending else {
            return Err(ChiefCursorError::NoPendingSnapshot);
        };
        if pending.assignment_revision != assignment_revision {
            return Err(ChiefCursorError::AssignmentChanged);
        }
        if pending.in_flight_turn_id.as_ref() != Some(turn_id) {
            return Err(ChiefCursorError::TurnMismatch);
        }
        let mut next = self.clone();
        let next_page = pending.next_page.saturating_add(1);
        if next_page >= pending.total_pages {
            next.observed_seq = self.observed_seq.max(pending.snapshot_seq);
            next.pending = None;
        } else {
            next.pending = Some(PendingSnapshot {
                next_page,
                in_flight_turn_id: None,
                in_flight_page: None,
                ..pending.clone()
            });
        }
        next.revision = self.revision.saturating_add(1);
        Ok(next)
    }

    /// Releases the in-flight binding on failure/cancellation while keeping `next_page` intact so
    /// retrying the same turn delivers the exact same persisted page bytes.
    pub fn release_failed_turn(&self, turn_id: &TurnId) -> Result<Self, ChiefCursorError> {
        let Some(pending) = &self.pending else {
            return Err(ChiefCursorError::NoPendingSnapshot);
        };
        if pending.in_flight_turn_id.as_ref() != Some(turn_id) {
            return Err(ChiefCursorError::TurnMismatch);
        }
        let mut next = self.clone();
        next.pending = Some(PendingSnapshot {
            in_flight_turn_id: None,
            in_flight_page: None,
            ..pending.clone()
        });
        next.revision = self.revision.saturating_add(1);
        Ok(next)
    }
}

pub fn chief_cursor_key(scope: &BoardScope, chief_bot_id: &BotId) -> String {
    format!("{}/{chief_bot_id}", scope.key())
}
