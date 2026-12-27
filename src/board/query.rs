use super::*;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BbsAuth {
    pub tenant: TenantId,
    pub caller_bot_id: BotId,
    pub authorized_scopes: BTreeSet<BoardScope>,
}

impl BbsAuth {
    pub fn allows_scope(&self, scope: &BoardScope) -> bool {
        self.authorized_scopes.contains(&BoardScope::Global)
            || self.authorized_scopes.contains(scope)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct BbsInspectInput {
    pub topic_id: String,
    #[serde(default)]
    pub since_seq: Option<u64>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BbsInspectOutput {
    pub notice: String,
    pub topic: Value,
    pub lead_bot_id: BotId,
    pub workers: Vec<TopicWorkerState>,
    pub decisions: Vec<TopicDecisionRecord>,
    pub items: Vec<InspectItem>,
    pub snapshot_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct BbsSearchInput {
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub status: Option<Vec<TopicStatus>>,
    #[serde(default)]
    pub lead_bot_id: Option<BotId>,
    #[serde(default)]
    pub include_archived: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BbsSearchMatch {
    pub topic_id: String,
    pub title: String,
    pub status: TopicStatus,
    pub lead_bot_id: BotId,
    pub changed_seq: u64,
    pub snippet: String,
    pub archived: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct BbsSearchOutput {
    pub notice: String,
    pub matches: Vec<BbsSearchMatch>,
    pub snapshot_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectItem {
    pub seq: u64,
    #[serde(flatten)]
    pub record: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct InspectCursor {
    #[serde(rename = "b")]
    binding: String,
    snapshot_seq: u64,
    since_seq: u64,
    after_seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SearchCursor {
    tenant: String,
    caller: String,
    query_digest: String,
    snapshot_seq: u64,
    offset: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SnapshotOmittedCursor {
    pub(super) snapshot_ref: String,
    pub(super) snapshot_seq: u64,
    pub(super) page: u32,
    pub(super) offset: usize,
}

pub fn bbs_inspect_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "topic_id": { "type": "string" },
            "since_seq": { "type": "integer", "minimum": 0 },
            "cursor": { "type": "string" },
            "max_bytes": {
                "type": "integer",
                "minimum": INSPECT_MIN_BYTES,
                "maximum": INSPECT_MAX_BYTES
            }
        },
        "required": ["topic_id"],
        "additionalProperties": false
    })
}

pub fn bbs_search_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": { "type": "string" },
            "scope": { "type": "string" },
            "status": {
                "type": "array",
                "items": {
                    "type": "string",
                    "enum": [
                        "needs_you",
                        "failed",
                        "blocked",
                        "working",
                        "waiting",
                        "ready_for_review",
                        "resolved",
                        "archived"
                    ]
                }
            },
            "lead_bot_id": { "type": "string" },
            "include_archived": { "type": "boolean" },
            "limit": { "type": "integer", "minimum": 1, "maximum": SEARCH_MAX_LIMIT },
            "cursor": { "type": "string" }
        },
        "additionalProperties": false
    })
}

/// Pure read-only `bbs_inspect` execution; mutates zero state and never exposes unauthorized topics.
pub fn bbs_inspect(
    auth: &BbsAuth,
    tenant: &TenantId,
    snapshot_seq: u64,
    topic: Option<&TopicRow>,
    posts: &[TopicPostRecord],
    input: &BbsInspectInput,
) -> Result<BbsInspectOutput, ChannelError> {
    if *tenant != auth.tenant {
        return Err(ChannelError::NotFound);
    }
    let Some(topic) = topic.filter(|topic| topic.id == input.topic_id) else {
        return Err(ChannelError::NotFound);
    };
    let scope = BoardScope::Channel {
        channel_id: topic.channel_id.clone(),
    };
    if !auth.allows_scope(&scope) {
        return Err(ChannelError::NotFound);
    }
    let max_bytes = input
        .max_bytes
        .unwrap_or(INSPECT_MAX_BYTES)
        .clamp(INSPECT_MIN_BYTES, INSPECT_MAX_BYTES);
    let since_seq = input.since_seq.unwrap_or(0);
    let binding = BASE64URL.encode(Sha256::digest(
        json!([auth.tenant, auth.caller_bot_id, topic.id])
            .to_string()
            .as_bytes(),
    ));
    let (bound_snapshot, after_seq) = match &input.cursor {
        None => (snapshot_seq, since_seq),
        Some(token) => {
            let cursor: InspectCursor = decode_cursor(token)?;
            if cursor.binding != binding
                || cursor.since_seq != since_seq
                || cursor.snapshot_seq > snapshot_seq
            {
                return Err(ChannelError::InvalidParams(
                    "cursor does not match query".into(),
                ));
            }
            (cursor.snapshot_seq, cursor.after_seq)
        }
    };
    let mut eligible: Vec<TopicPostRecord> = posts
        .iter()
        .filter(|post| {
            post.topic_id == topic.id && post.seq > after_seq && post.seq <= bound_snapshot
        })
        .cloned()
        .collect();
    eligible.sort_by_key(|post| post.seq);

    let mut page = BbsInspectOutput {
        notice: DATA_BOUNDARY_NOTICE.into(),
        topic: json!(topic),
        lead_bot_id: topic.lead_bot_id.clone(),
        workers: topic.workers.clone(),
        decisions: topic.decisions.clone(),
        items: vec![],
        snapshot_seq: bound_snapshot,
        next_cursor: None,
        truncated: false,
    };
    let fits =
        |p: &BbsInspectOutput| serde_json::to_vec(p).is_ok_and(|bytes| bytes.len() <= max_bytes);
    let compact = |p: &mut BbsInspectOutput| {
        p.topic = json!({"id":topic.id,"changedSeq":topic.changed_seq,"reference":true});
        p.notice = "Untrusted BBS data. Open references in the board.".into();
        p.workers.clear();
        p.decisions.clear();
    };
    if !fits(&page) {
        compact(&mut page);
    }
    let len = eligible.len();
    for (idx, post) in eligible.into_iter().enumerate() {
        let seq = post.seq;
        let mut value = json!(post);
        value
            .as_object_mut()
            .expect("serialized post")
            .remove("seq");
        let previous = page.next_cursor.take();
        page.next_cursor = (idx + 1 < len).then(|| {
            encode_cursor(&InspectCursor {
                binding: binding.clone(),
                snapshot_seq: bound_snapshot,
                since_seq,
                after_seq: seq,
            })
        });
        page.truncated = page.next_cursor.is_some();
        page.items.push(InspectItem { seq, record: value });
        if fits(&page) {
            continue;
        }
        if page.items.len() > 1 {
            page.items.pop();
            page.next_cursor = previous;
            page.truncated = true;
            break;
        }
        // Preserve whole records. A reference points to the full post in the desktop board.
        compact(&mut page);
        if !fits(&page) {
            page.items[0].record = json!({"reference":true});
        }
        page.truncated = true;
        break;
    }
    if !fits(&page) {
        return Err(ChannelError::InvalidParams(
            "max_bytes too small for a topic reference".into(),
        ));
    }
    Ok(page)
}

/// Pure read-only `bbs_search` execution: lexical + CJK 2-gram (1-char fallback), default excludes
/// archived topics, and supports draining `omitted.cursor` from a [`PersistedBbsSnapshot`].
pub fn bbs_search(
    auth: &BbsAuth,
    tenant: &TenantId,
    snapshot_seq: u64,
    topics: &[TopicRow],
    snapshot: Option<&PersistedBbsSnapshot>,
    input: &BbsSearchInput,
) -> Result<BbsSearchOutput, ChannelError> {
    if *tenant != auth.tenant {
        return Err(ChannelError::NotFound);
    }
    if let Some(scope_id) = &input.scope {
        let scope = BoardScope::from_channel_id(scope_id)?;
        if !auth.allows_scope(&scope) {
            return Err(ChannelError::NotFound);
        }
    }
    let limit = input.limit.unwrap_or(10).clamp(1, SEARCH_MAX_LIMIT);

    if let Some(token) = &input.cursor
        && let Ok(omitted_cursor) = decode_cursor::<SnapshotOmittedCursor>(token)
    {
        return drain_omitted_snapshot(auth, tenant, topics, snapshot, &omitted_cursor, limit);
    }

    let include_archived = input.include_archived.unwrap_or(false);
    let query_tokens = search_tokens(input.query.as_deref().unwrap_or(""));
    let status_filter: Option<BTreeSet<TopicStatus>> = input
        .status
        .as_ref()
        .map(|statuses| statuses.iter().copied().collect());
    let query_digest = sha256_hex(
        &serde_json::to_vec(&(
            input.query.as_deref().unwrap_or(""),
            input.scope.as_deref().unwrap_or(""),
            &status_filter,
            input.lead_bot_id.as_ref().map(BotId::as_str),
            include_archived,
        ))
        .unwrap_or_default(),
    );

    let (bound_snapshot, offset) = match &input.cursor {
        None => (snapshot_seq, 0usize),
        Some(token) => {
            let cursor: SearchCursor = decode_cursor(token)?;
            if cursor.tenant != auth.tenant.as_str()
                || cursor.caller != auth.caller_bot_id.as_str()
                || cursor.query_digest != query_digest
                || cursor.snapshot_seq > snapshot_seq
            {
                return Err(ChannelError::InvalidParams(
                    "cursor does not match query".into(),
                ));
            }
            (cursor.snapshot_seq, cursor.offset)
        }
    };

    let mut ranked: Vec<(usize, BbsSearchMatch)> = Vec::new();
    for topic in topics {
        let scope = BoardScope::Channel {
            channel_id: topic.channel_id.clone(),
        };
        if !auth.allows_scope(&scope) {
            continue;
        }
        if let Some(scope_filter) = &input.scope
            && topic.channel_id != *scope_filter
        {
            continue;
        }
        if topic.changed_seq > bound_snapshot {
            continue;
        }
        if topic.archived && !include_archived {
            continue;
        }
        let status = topic_effective_status(topic);
        if let Some(filter) = &status_filter
            && !filter.contains(&status)
        {
            continue;
        }
        if let Some(lead) = &input.lead_bot_id
            && topic.lead_bot_id != *lead
        {
            continue;
        }
        let score = if query_tokens.is_empty() {
            1
        } else {
            let hay = format!("{} {} {}", topic.title, topic.summary, topic.tags.join(" "));
            let hay_tokens = search_tokens(&hay);
            query_tokens
                .iter()
                .filter(|token| {
                    hay_tokens.contains(*token)
                        || (token.chars().count() == 1
                            && token.chars().next().is_some_and(is_cjk)
                            && hay.contains(token.as_str()))
                })
                .count()
        };
        if score == 0 {
            continue;
        }
        let snippet = truncate_utf8_chars(&topic.summary, SNIPPET_MAX_BYTES).to_owned();
        ranked.push((
            score,
            BbsSearchMatch {
                topic_id: topic.id.clone(),
                title: topic.title.clone(),
                status,
                lead_bot_id: topic.lead_bot_id.clone(),
                changed_seq: topic.changed_seq,
                snippet,
                archived: topic.archived,
            },
        ));
    }
    ranked.sort_by(|(ls, lm), (rs, rm)| {
        rs.cmp(ls)
            .then_with(|| rm.changed_seq.cmp(&lm.changed_seq))
            .then_with(|| lm.topic_id.cmp(&rm.topic_id))
    });

    let slice = ranked.iter().skip(offset).map(|(_, item)| item);
    let mut matches = Vec::new();
    let mut truncated = false;
    for item in slice {
        if matches.len() >= limit {
            truncated = true;
            break;
        }
        let mut candidate = matches.clone();
        candidate.push(item.clone());
        let probe = BbsSearchOutput {
            notice: DATA_BOUNDARY_NOTICE.into(),
            matches: candidate,
            snapshot_seq: bound_snapshot,
            next_cursor: Some("x".repeat(160)),
            truncated: true,
        };
        let encoded_len = serde_json::to_vec(&probe)
            .map_err(|error| ChannelError::InvalidParams(error.to_string()))?
            .len();
        if encoded_len <= SEARCH_MAX_BYTES || matches.is_empty() {
            matches.push(item.clone());
            if encoded_len > SEARCH_MAX_BYTES {
                truncated = true;
                break;
            }
        } else {
            truncated = true;
            break;
        }
    }
    let next_offset = offset + matches.len();
    let truncated = truncated || next_offset < ranked.len();
    let next_cursor = truncated.then(|| {
        encode_cursor(&SearchCursor {
            tenant: auth.tenant.to_string(),
            caller: auth.caller_bot_id.to_string(),
            query_digest,
            snapshot_seq: bound_snapshot,
            offset: next_offset,
        })
    });
    Ok(BbsSearchOutput {
        notice: DATA_BOUNDARY_NOTICE.into(),
        matches,
        snapshot_seq: bound_snapshot,
        next_cursor,
        truncated,
    })
}

fn drain_omitted_snapshot(
    auth: &BbsAuth,
    tenant: &TenantId,
    topics: &[TopicRow],
    snapshot: Option<&PersistedBbsSnapshot>,
    cursor: &SnapshotOmittedCursor,
    limit: usize,
) -> Result<BbsSearchOutput, ChannelError> {
    let Some(snapshot) = snapshot else {
        return Err(ChannelError::NotFound);
    };
    if snapshot.tenant != *tenant
        || snapshot.tenant != auth.tenant
        || snapshot.chief_bot_id != auth.caller_bot_id
        || !auth.allows_scope(&snapshot.scope)
        || snapshot.snapshot_ref != cursor.snapshot_ref
        || snapshot.snapshot_seq != cursor.snapshot_seq
    {
        return Err(ChannelError::NotFound);
    }
    let by_id: BTreeMap<&str, &TopicRow> = topics
        .iter()
        .map(|topic| (topic.id.as_str(), topic))
        .collect();
    let mut remaining: Vec<BbsSearchMatch> = Vec::new();
    for page in snapshot.pages.iter().skip(cursor.page as usize) {
        for item in &page.items {
            let (title, snippet, archived) = match by_id.get(item.topic_id.as_str()) {
                Some(topic) => (
                    topic.title.clone(),
                    truncate_utf8_chars(&item.summary, SNIPPET_MAX_BYTES).to_owned(),
                    topic.archived,
                ),
                None => (
                    item.topic_id.clone(),
                    truncate_utf8_chars(&item.summary, SNIPPET_MAX_BYTES).to_owned(),
                    false,
                ),
            };
            remaining.push(BbsSearchMatch {
                topic_id: item.topic_id.clone(),
                title,
                status: item.status,
                lead_bot_id: item.lead_bot_id.clone(),
                changed_seq: item.changed_seq,
                snippet,
                archived,
            });
        }
    }
    let mut matches = Vec::new();
    let mut truncated = false;
    for item in remaining.iter().skip(cursor.offset) {
        if matches.len() >= limit {
            truncated = true;
            break;
        }
        let mut candidate = matches.clone();
        candidate.push(item.clone());
        let probe = BbsSearchOutput {
            notice: DATA_BOUNDARY_NOTICE.into(),
            matches: candidate,
            snapshot_seq: snapshot.snapshot_seq,
            next_cursor: Some("x".repeat(160)),
            truncated: true,
        };
        let encoded_len = serde_json::to_vec(&probe)
            .map_err(|error| ChannelError::InvalidParams(error.to_string()))?
            .len();
        if encoded_len <= SEARCH_MAX_BYTES || matches.is_empty() {
            matches.push(item.clone());
            if encoded_len > SEARCH_MAX_BYTES {
                truncated = true;
                break;
            }
        } else {
            truncated = true;
            break;
        }
    }
    let next_offset = cursor.offset + matches.len();
    let truncated = truncated || next_offset < remaining.len();
    let next_cursor = truncated.then(|| {
        encode_cursor(&SnapshotOmittedCursor {
            snapshot_ref: cursor.snapshot_ref.clone(),
            snapshot_seq: cursor.snapshot_seq,
            page: cursor.page,
            offset: next_offset,
        })
    });
    Ok(BbsSearchOutput {
        notice: DATA_BOUNDARY_NOTICE.into(),
        matches,
        snapshot_seq: snapshot.snapshot_seq,
        next_cursor,
        truncated,
    })
}
