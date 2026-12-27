use super::*;
/// Product-namespace SQLite persistence over `byok-store` `extension_rows` (`Format::version = 8`).
#[derive(Clone)]
pub struct ChannelsStore {
    pub(crate) captures: Arc<reports::plugin::Captures>,
    pub(crate) report_plugins: Option<byok_device::plugins::Plugins>,
    pub(super) retries: Arc<reports::surface::Retries>,
    pub(crate) profile_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) suggest: Arc<std::sync::atomic::AtomicBool>,
    pub store: Arc<SqliteStore>,
    pub tenant: TenantId,
}

impl ChannelsStore {
    pub fn new(store: Arc<SqliteStore>, tenant: TenantId) -> Self {
        Self {
            store,
            tenant,
            suggest: Arc::default(),
            captures: Arc::default(),
            report_plugins: None,
            retries: Arc::default(),
            profile_lock: Arc::default(),
        }
    }

    pub async fn load_channel(
        &self,
        id: &str,
    ) -> Result<Option<Versioned<ChannelRow>>, ChannelError> {
        load_json(&*self.store, &self.tenant, CHANNEL_AREA, id).await
    }

    pub async fn save_channel(
        &self,
        channel: &ChannelRow,
        expected: Option<u64>,
    ) -> Result<(), ChannelError> {
        let change = json_change(
            CHANNEL_AREA,
            channel.id.clone(),
            expected,
            channel,
            vec![Place {
                index: "all".into(),
                group: String::new(),
                at: channel.updated_at,
            }],
        )?;
        write_rows(&*self.store, &self.tenant, Vec::new(), vec![change]).await?;
        Ok(())
    }

    pub async fn list_channels(&self) -> Result<Vec<ChannelRow>, ChannelError> {
        let mut channels: Vec<ChannelRow> = self
            .list_all_channels()
            .await?
            .into_iter()
            .filter(|channel| !channel.archived)
            .collect();
        channels.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(channels)
    }

    pub async fn list_all_channels(&self) -> Result<Vec<ChannelRow>, ChannelError> {
        let mut out = Vec::new();
        let mut last = None;
        loop {
            let page = self
                .store
                .places(
                    &self.tenant,
                    CHANNEL_AREA,
                    "all",
                    "",
                    last.as_ref(),
                    STORE_PAGE,
                )
                .await?;
            if page.is_empty() {
                return Ok(out);
            }
            last = page.last().cloned();
            let done = page.len() < STORE_PAGE as usize;
            for (_, key) in page {
                if let Some(row) = self.load_channel(&key).await? {
                    out.push(row.value);
                }
            }
            if done {
                return Ok(out);
            }
        }
    }

    pub async fn load_chief_assignment(
        &self,
        scope: &BoardScope,
    ) -> Result<Option<Versioned<ChiefAssignment>>, ChannelError> {
        load_json(&*self.store, &self.tenant, CHIEF_AREA, &scope.key()).await
    }

    pub async fn save_chief_assignment(
        &self,
        assignment: &ChiefAssignment,
        expected: Option<u64>,
    ) -> Result<(), ChannelError> {
        let places = assignment
            .bot_id
            .as_ref()
            .map(|bot_id| Place {
                index: "bot".into(),
                group: bot_id.to_string(),
                at: assignment.revision,
            })
            .into_iter()
            .collect();
        let change = json_change(
            CHIEF_AREA,
            assignment.scope.key(),
            expected,
            assignment,
            places,
        )?;
        let mut changes = vec![change];
        let mut checks = vec![];
        if let Some(bot) = &assignment.bot_id {
            let current = self.load_chief_cursor(&assignment.scope, bot).await?;
            let mut cursor =
                ChiefCursor::new(self.tenant.clone(), assignment.scope.clone(), bot.clone());
            if let Some(head) = load_json::<BbsHead>(
                &*self.store,
                &self.tenant,
                BBS_HEAD_AREA,
                &BoardScope::Global.key(),
            )
            .await?
            {
                cursor.observed_seq = head.value.latest_seq();
                checks.push(RowCheck {
                    area: BBS_HEAD_AREA.into(),
                    key: BoardScope::Global.key(),
                    revision: head.revision,
                });
            }
            changes.push(json_change(
                CHIEF_CURSOR_AREA,
                cursor.key(),
                (current.revision > 0).then_some(current.revision),
                &cursor,
                vec![],
            )?);
        }
        write_rows(&*self.store, &self.tenant, checks, changes).await?;
        Ok(())
    }

    pub async fn list_chief_scopes_for_bot(
        &self,
        bot_id: &BotId,
    ) -> Result<Vec<(BoardScope, u64)>, ChannelError> {
        let channel = bot_id.to_string();
        let mut out = Vec::new();
        let mut last = None;
        loop {
            let page = self
                .store
                .places(
                    &self.tenant,
                    CHIEF_AREA,
                    "bot",
                    &channel,
                    last.as_ref(),
                    STORE_PAGE,
                )
                .await?;
            if page.is_empty() {
                return Ok(out);
            }
            last = page.last().cloned();
            let done = page.len() < STORE_PAGE as usize;
            for (_, key) in page {
                if let Some(row) =
                    load_json::<ChiefAssignment>(&*self.store, &self.tenant, CHIEF_AREA, &key)
                        .await?
                    && row.value.bot_id.as_ref() == Some(bot_id)
                {
                    out.push((row.value.scope, row.value.revision));
                }
            }
            if done {
                return Ok(out);
            }
        }
    }

    pub async fn load_topic(
        &self,
        topic_id: &str,
    ) -> Result<Option<Versioned<TopicRow>>, ChannelError> {
        load_json(&*self.store, &self.tenant, TOPIC_AREA, topic_id).await
    }

    pub async fn archive_stale(&self, now: u64) -> Result<(), ChannelError> {
        for id in stale_topic_ids(&self.list_all_topics().await?, now) {
            let Some(mut current) = self.load_topic(&id).await? else {
                continue;
            };
            if stale_topic_ids(std::slice::from_ref(&current.value), now).is_empty() {
                continue;
            }
            current.value.archived = true;
            current.value.lead_revision += 1;
            let changes = self
                .topic_changes(
                    &BoardScope::Global,
                    &mut current.value,
                    Some(current.revision),
                )
                .await?;
            match write_rows(&*self.store, &self.tenant, vec![], changes).await {
                Ok(()) | Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub async fn list_topics(&self, channel_id: &str) -> Result<Vec<TopicRow>, ChannelError> {
        let mut out = Vec::new();
        let mut last = None;
        loop {
            let page = self
                .store
                .places(
                    &self.tenant,
                    TOPIC_AREA,
                    "group",
                    channel_id,
                    last.as_ref(),
                    STORE_PAGE,
                )
                .await?;
            if page.is_empty() {
                return Ok(out);
            }
            last = page.last().cloned();
            let done = page.len() < STORE_PAGE as usize;
            for (_, key) in page {
                if let Some(row) = self.load_topic(&key).await? {
                    out.push(row.value);
                }
            }
            if done {
                return Ok(out);
            }
        }
    }

    pub async fn list_all_topics(&self) -> Result<Vec<TopicRow>, ChannelError> {
        let mut out = Vec::new();
        for channel in self.list_all_channels().await? {
            out.extend(self.list_topics(&channel.id).await?);
        }
        Ok(out)
    }

    pub async fn list_posts(&self, topic_id: &str) -> Result<Vec<TopicPostRecord>, ChannelError> {
        let mut out = Vec::new();
        let mut last = None;
        loop {
            let page = self
                .store
                .places(
                    &self.tenant,
                    TOPIC_POST_AREA,
                    "topic",
                    topic_id,
                    last.as_ref(),
                    STORE_PAGE,
                )
                .await?;
            if page.is_empty() {
                out.sort_by_key(|post: &TopicPostRecord| post.seq);
                return Ok(out);
            }
            last = page.last().cloned();
            let done = page.len() < STORE_PAGE as usize;
            for (_, key) in page {
                if let Some(row) =
                    load_json::<TopicPostRecord>(&*self.store, &self.tenant, TOPIC_POST_AREA, &key)
                        .await?
                {
                    out.push(row.value);
                }
            }
            if done {
                out.sort_by_key(|post: &TopicPostRecord| post.seq);
                return Ok(out);
            }
        }
    }

    pub async fn find_post_by_action(
        &self,
        action_id: &str,
    ) -> Result<Option<Versioned<TopicPostRecord>>, ChannelError> {
        let page = self
            .store
            .places(&self.tenant, TOPIC_POST_AREA, "action", action_id, None, 1)
            .await?;
        let Some((_, key)) = page.into_iter().next() else {
            return Ok(None);
        };
        load_json(&*self.store, &self.tenant, TOPIC_POST_AREA, &key).await
    }

    pub async fn load_bbs_head_seq(&self, scope: &BoardScope) -> Result<u64, ChannelError> {
        let row: Option<Versioned<BbsHead>> =
            load_json(&*self.store, &self.tenant, BBS_HEAD_AREA, &scope.key()).await?;
        Ok(row.map_or(0, |row| row.value.latest_seq()))
    }

    /// The topic and its position in the board must move in the caller's transaction.
    pub(super) async fn topic_changes(
        &self,
        scope: &BoardScope,
        next: &mut TopicRow,
        expected: Option<u64>,
    ) -> Result<Vec<RowChange>, ChannelError> {
        let old =
            load_json::<BbsHead>(&*self.store, &self.tenant, BBS_HEAD_AREA, &scope.key()).await?;
        let head_rev = old.as_ref().map(|row| row.revision);
        let mut head = old.map_or_else(|| BbsHead::new(scope.clone()), |row| row.value);
        next.changed_seq = head.allocate();
        Ok(vec![
            json_change(BBS_HEAD_AREA, scope.key(), head_rev, &head, Vec::new())?,
            json_change(
                TOPIC_AREA,
                next.id.clone(),
                expected,
                next,
                vec![Place {
                    index: "group".into(),
                    group: next.channel_id.clone(),
                    at: next.changed_seq,
                }],
            )?,
        ])
    }

    pub async fn bump_topic_changed(
        &self,
        scope: &BoardScope,
        topic_id: &str,
        mut update: impl FnMut(&mut TopicRow),
    ) -> Result<TopicRow, ChannelError> {
        for _ in 0..MAX_CAS_RETRIES {
            let current = self
                .load_topic(topic_id)
                .await?
                .ok_or(ChannelError::NotFound)?;
            let mut next = current.value;
            update(&mut next);
            let changes = self
                .topic_changes(scope, &mut next, Some(current.revision))
                .await?;
            match write_rows(&*self.store, &self.tenant, Vec::new(), changes).await {
                Ok(()) => return Ok(next),
                Err(StoreError::Conflict) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(StoreError::Conflict.into())
    }

    /// Atomically allocates the next `bbs_seq` via the locked `boki.bbs_head` row and writes
    /// the post (and updated topic `changed_seq`) in one SQLite commit.
    pub async fn record_topic_post(
        &self,
        scope: &BoardScope,
        topic: &TopicRow,
        mut post: TopicPostRecord,
    ) -> Result<(u64, TopicRow, TopicPostRecord), ChannelError> {
        for _ in 0..MAX_CAS_RETRIES {
            let current = self.load_topic(&topic.id).await?;
            let expected = current.as_ref().map(|row| row.revision);
            let mut next_topic = current.map_or_else(|| topic.clone(), |row| row.value);
            if next_topic.archived {
                return Err(ChannelError::InvalidParams("topic is archived".into()));
            }
            if next_topic.channel_id != topic.channel_id {
                return Err(ChannelError::NotFound);
            }
            next_topic.updated_at = next_topic.updated_at.max(post.at);
            next_topic.summary = excerpt(&post.text, 768);
            next_topic.last_delivery_id = None;
            let mut changes = self.topic_changes(scope, &mut next_topic, expected).await?;
            // Check after reading the head: a concurrent post with the same action
            // either has a receipt now or will conflict on that head.
            if let Some(old) = self.find_post_by_action(&post.action_id).await? {
                if old.value.topic_id != topic.id
                    || old.value.text != post.text
                    || old.value.targets != post.targets
                    || old.value.author != post.author
                {
                    return Err(ChannelError::Conflict("action ID already used".into()));
                }
                let saved = self
                    .load_topic(&old.value.topic_id)
                    .await?
                    .ok_or(ChannelError::NotFound)?;
                return Ok((old.value.seq, saved.value, old.value));
            }
            let seq = next_topic.changed_seq;
            post.seq = seq;
            if post.kind == TopicPostKind::Post && !post.delivered {
                changes.push(Work::new(&post, &next_topic.lead_bot_id).change(None)?);
            }
            changes.push(json_change(
                TOPIC_POST_AREA,
                format!("{}/{seq:020}", next_topic.id),
                None,
                &post,
                post_places(&post),
            )?);
            match write_rows(&*self.store, &self.tenant, Vec::new(), changes).await {
                Ok(()) => return Ok((seq, next_topic, post)),
                Err(StoreError::Conflict) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(StoreError::Conflict.into())
    }

    pub async fn reassign_topic_lead(
        &self,
        topic_id: &str,
        new_lead: BotId,
        expected_lead_revision: u64,
        now: u64,
    ) -> Result<TopicRow, ChannelError> {
        for _ in 0..MAX_CAS_RETRIES {
            let current = self
                .load_topic(topic_id)
                .await?
                .ok_or(ChannelError::NotFound)?;
            if current.value.lead_revision != expected_lead_revision {
                return Err(ChannelError::Conflict("lead revision mismatch".into()));
            }
            let mut next = current.value;
            next.lead_bot_id = new_lead.clone();
            next.lead_revision = next
                .lead_revision
                .checked_add(1)
                .ok_or_else(|| ChannelError::Conflict("lead revision exhausted".into()))?;
            next.updated_at = next.updated_at.max(now);
            let changes = self
                .topic_changes(&BoardScope::Global, &mut next, Some(current.revision))
                .await?;
            match write_rows(&*self.store, &self.tenant, Vec::new(), changes).await {
                Ok(()) => return Ok(next),
                Err(StoreError::Conflict) => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(StoreError::Conflict.into())
    }

    /// The SDK commits these writes with the final answer. A concurrent reassignment
    /// changes the topic revision, forcing the SDK to re-evaluate publication rights.
    pub async fn lead_answer(
        &self,
        root: &TurnId,
        bot: &BotId,
        answer: &str,
        made: &[byok_bot_collaboration::rules::Row],
        at: u64,
    ) -> Result<LeadAnswer, ChannelError> {
        use byok_bot_collaboration::rules::Row;
        // An interim response must not consume the assignment's only publication.
        // Cards and questions are still surfaced independently by the SDK.
        if made.iter().any(|row| {
            matches!(row, Row::Turn(turn) if &turn.root == root)
                || matches!(row, Row::Question(ask) if &ask.about.root == root)
                || matches!(row, Row::Card(card) if &card.about.root == root)
        }) {
            return Ok(LeadAnswer::EvidenceOnly);
        }
        let Some(mut dispatch) = load_json::<LeadDispatch>(
            &*self.store,
            &self.tenant,
            LEAD_DISPATCH_AREA,
            root.as_str(),
        )
        .await?
        else {
            return Ok(LeadAnswer::EvidenceOnly);
        };
        let Some(mut current) = self.load_topic(&dispatch.value.topic_id).await? else {
            return Ok(LeadAnswer::EvidenceOnly);
        };
        if current.value.archived
            || dispatch.value.bot_id != *bot
            || !matches!(
                decide_lead_delivery(&current.value, &dispatch.value),
                LeadDeliveryOutcome::Delivered { .. }
            )
        {
            return Ok(LeadAnswer::EvidenceOnly);
        }
        dispatch.value.published = true;
        // The Outbox can become visible before the coordinator materializes the reply post.
        // Commit exactly the SDK's authorized answer with the delivery marker.
        current.value.summary = excerpt(answer, 1600);
        current.value.last_delivery_id = Some(dispatch.value.delivery_id.clone());
        current.value.updated_at = current.value.updated_at.max(at);
        let mut changes = self
            .topic_changes(
                &BoardScope::Global,
                &mut current.value,
                Some(current.revision),
            )
            .await?;
        changes.push(json_change(
            LEAD_DISPATCH_AREA,
            root.to_string(),
            Some(dispatch.revision),
            &dispatch.value,
            Vec::new(),
        )?);
        Ok(LeadAnswer::Publish(changes))
    }

    pub async fn load_chief_cursor(
        &self,
        scope: &BoardScope,
        chief_bot_id: &BotId,
    ) -> Result<Versioned<ChiefCursor>, ChannelError> {
        let key = chief_cursor_key(scope, chief_bot_id);
        let row: Option<Versioned<ChiefCursor>> =
            load_json(&*self.store, &self.tenant, CHIEF_CURSOR_AREA, &key).await?;
        Ok(row.unwrap_or_else(|| Versioned {
            revision: 0,
            value: ChiefCursor::new(self.tenant.clone(), scope.clone(), chief_bot_id.clone()),
        }))
    }

    pub async fn save_chief_cursor_cas(
        &self,
        cursor: &ChiefCursor,
        expected_store_revision: Option<u64>,
    ) -> Result<(), ChannelError> {
        let places = cursor
            .pending
            .as_ref()
            .map(|pending| Place {
                index: "pending".into(),
                group: String::new(),
                at: pending.snapshot_seq,
            })
            .into_iter()
            .collect();
        let change = json_change(
            CHIEF_CURSOR_AREA,
            cursor.key(),
            expected_store_revision,
            cursor,
            places,
        )?;
        write_rows(&*self.store, &self.tenant, Vec::new(), vec![change]).await?;
        Ok(())
    }

    pub async fn list_pending_chief_cursors(
        &self,
    ) -> Result<Vec<Versioned<ChiefCursor>>, ChannelError> {
        let mut out = Vec::new();
        let mut last = None;
        loop {
            let page = self
                .store
                .places(
                    &self.tenant,
                    CHIEF_CURSOR_AREA,
                    "pending",
                    "",
                    last.as_ref(),
                    STORE_PAGE,
                )
                .await?;
            if page.is_empty() {
                return Ok(out);
            }
            last = page.last().cloned();
            let done = page.len() < STORE_PAGE as usize;
            for (_, key) in page {
                if let Some(row) =
                    load_json::<ChiefCursor>(&*self.store, &self.tenant, CHIEF_CURSOR_AREA, &key)
                        .await?
                    && row.value.pending.is_some()
                {
                    out.push(row);
                }
            }
            if done {
                return Ok(out);
            }
        }
    }

    /// Derives caller scope strictly from authenticated `Caller<'_>` and persisted assignments.
    pub async fn load_auth_for_caller(
        &self,
        tenant: &TenantId,
        caller_bot_id: &BotId,
    ) -> Result<BbsAuth, ChannelError> {
        if *tenant != self.tenant {
            return Err(ChannelError::NotFound);
        }
        let mut authorized_scopes = BTreeSet::new();
        for (scope, _) in self.list_chief_scopes_for_bot(caller_bot_id).await? {
            authorized_scopes.insert(scope);
        }
        if !authorized_scopes.contains(&BoardScope::Global) {
            for topic in self.list_all_topics().await? {
                if &topic.lead_bot_id == caller_bot_id
                    || topic.bot_roots.contains_key(caller_bot_id)
                {
                    authorized_scopes.insert(BoardScope::Channel {
                        channel_id: topic.channel_id,
                    });
                }
            }
        }
        Ok(BbsAuth {
            tenant: self.tenant.clone(),
            caller_bot_id: caller_bot_id.clone(),
            authorized_scopes,
        })
    }

    /// Freezes a bounded `<bbs_delta>` snapshot page and binds `turn_id` on each active Chief
    /// scope when the owner speaks directly to that Chief's `main` thread.
    pub async fn prepare_chief_delta(
        &self,
        caller_bot_id: &BotId,
        is_main_thread: bool,
        turn_id: &TurnId,
        _now: u64,
    ) -> Result<BoundChiefDelta, ChannelError> {
        if !is_main_thread {
            return Ok(BoundChiefDelta::default());
        }
        let mut scopes = self.list_chief_scopes_for_bot(caller_bot_id).await?;
        if scopes.is_empty() {
            return Ok(BoundChiefDelta::default());
        }
        if let Some(global) = scopes
            .iter()
            .find(|(scope, _)| *scope == BoardScope::Global)
            .cloned()
        {
            scopes = vec![global];
        } else {
            scopes.sort_by(|(left, _), (right, _)| left.cmp(right));
        }

        let head_seq = self.load_bbs_head_seq(&BoardScope::Global).await?;
        let mut bound = BoundChiefDelta::default();
        for (scope, assignment_revision) in scopes {
            let assignment = self
                .load_chief_assignment(&scope)
                .await?
                .ok_or(ChannelError::NotFound)?;
            if assignment.value.bot_id.as_ref() != Some(caller_bot_id)
                || assignment.value.revision != assignment_revision
            {
                continue;
            }
            let check = RowCheck {
                area: CHIEF_AREA.into(),
                key: scope.key(),
                revision: assignment.revision,
            };

            let versioned = self.load_chief_cursor(&scope, caller_bot_id).await?;
            let expected = (versioned.revision > 0).then_some(versioned.revision);
            let mut cursor = versioned.value;
            if cursor
                .pending
                .as_ref()
                .is_some_and(|pending| pending.assignment_revision != assignment_revision)
            {
                cursor.pending = None;
            }
            if cursor.pending.is_none() && head_seq > cursor.observed_seq {
                let topics = match &scope {
                    BoardScope::Global => self.list_all_topics().await?,
                    BoardScope::Channel { channel_id } => self.list_topics(channel_id).await?,
                };
                // Never persist a mixed snapshot under a head that changed while reading channels.
                if self.load_bbs_head_seq(&BoardScope::Global).await? != head_seq {
                    return Err(ChannelError::Conflict(
                        "Board changed while preparing the Chief update. Retry.".into(),
                    ));
                }
                let candidates: Vec<BbsDeltaCandidate> =
                    topics.iter().map(delta_candidate_of).collect();
                let snapshot_ref = format!(
                    "bbs-{}-{}",
                    &sha256_hex(
                        format!(
                            "{}/{}/{}/{}/{}",
                            scope.key(),
                            caller_bot_id,
                            assignment_revision,
                            cursor.observed_seq,
                            head_seq
                        )
                        .as_bytes()
                    )[..24],
                    head_seq
                );
                let pages = build_bbs_delta(
                    cursor.observed_seq,
                    head_seq,
                    &snapshot_ref,
                    &candidates,
                    &BTreeSet::new(),
                    DeltaBudget::default(),
                );
                if let Some(next_cursor) = cursor.begin_snapshot(
                    head_seq,
                    snapshot_ref.clone(),
                    pages.len().try_into().unwrap_or(u32::MAX),
                    assignment_revision,
                ) {
                    let snapshot = PersistedBbsSnapshot {
                        snapshot_ref,
                        tenant: self.tenant.clone(),
                        scope: scope.clone(),
                        chief_bot_id: caller_bot_id.clone(),
                        assignment_revision,
                        since_seq: cursor.observed_seq,
                        snapshot_seq: head_seq,
                        pages,
                    };
                    match self.save_snapshot(&snapshot).await {
                        Ok(()) | Err(ChannelError::Store(StoreError::Conflict)) => {}
                        Err(error) => return Err(error),
                    }
                    cursor = next_cursor;
                }
            }
            let Some(pending) = cursor.pending.clone() else {
                continue;
            };
            let (next, index) = match cursor.bind_page_turn(turn_id, assignment_revision) {
                Ok(v) => v,
                Err(ChiefCursorError::PageAlreadyInFlight) => continue,
                Err(e) => return Err(ChannelError::Conflict(e.to_string())),
            };
            let snapshot = self
                .load_snapshot(&pending.snapshot_ref)
                .await?
                .ok_or(ChannelError::NotFound)?;
            let page = snapshot
                .pages
                .get(index as usize)
                .ok_or(ChannelError::NotFound)?;
            bound.quoted.push(render_trailing_data_block(page));
            bound.basis.push(check);
            bound.changes.push(json_change(
                CHIEF_CURSOR_AREA,
                next.key(),
                expected,
                &next,
                vec![Place {
                    index: "pending".into(),
                    group: String::new(),
                    at: pending.snapshot_seq,
                }],
            )?);
            break;
        }
        Ok(bound)
    }

    pub async fn reconcile_chief_cursors(&self, bots: &Reader) -> Result<(), ChannelError> {
        for versioned in self.list_pending_chief_cursors().await? {
            let Some(pending) = &versioned.value.pending else {
                continue;
            };
            let Some(turn_id) = &pending.in_flight_turn_id else {
                continue;
            };
            let Some(current) = self.load_chief_assignment(&versioned.value.scope).await? else {
                continue;
            };
            if current.value.bot_id.as_ref() != Some(&versioned.value.chief_bot_id)
                || current.value.revision != pending.assignment_revision
            {
                continue;
            }
            let Some(end) = bots.turn_end(&self.tenant, turn_id).await? else {
                continue;
            };
            let next = match end.ending {
                Ending::Succeeded { .. } => versioned
                    .value
                    .confirm_page_delivered(turn_id, pending.assignment_revision),
                Ending::Failed { .. } | Ending::Cancelled | Ending::Superseded => {
                    versioned.value.release_failed_turn(turn_id)
                }
            };
            let Ok(next) = next else {
                continue;
            };
            let check = RowCheck {
                area: CHIEF_AREA.into(),
                key: current.value.scope.key(),
                revision: current.revision,
            };
            let change = json_change(
                CHIEF_CURSOR_AREA,
                next.key(),
                Some(versioned.revision),
                &next,
                vec![],
            )?;
            match write_rows(&*self.store, &self.tenant, vec![check], vec![change])
                .await
                .map_err(ChannelError::from)
            {
                Ok(()) | Err(ChannelError::Store(StoreError::Conflict)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub async fn save_snapshot(&self, snapshot: &PersistedBbsSnapshot) -> Result<(), ChannelError> {
        let change = json_change(
            BBS_SNAPSHOT_AREA,
            snapshot.snapshot_ref.clone(),
            None,
            snapshot,
            Vec::new(),
        )?;
        write_rows(&*self.store, &self.tenant, Vec::new(), vec![change]).await?;
        Ok(())
    }

    pub async fn load_snapshot(
        &self,
        snapshot_ref: &str,
    ) -> Result<Option<PersistedBbsSnapshot>, ChannelError> {
        let row: Option<Versioned<PersistedBbsSnapshot>> =
            load_json(&*self.store, &self.tenant, BBS_SNAPSHOT_AREA, snapshot_ref).await?;
        Ok(row.map(|row| row.value))
    }
}

pub(super) fn post_places(post: &TopicPostRecord) -> Vec<Place> {
    vec![
        Place {
            index: "topic".into(),
            group: post.topic_id.clone(),
            at: post.seq,
        },
        Place {
            index: "action".into(),
            group: post.action_id.clone(),
            at: post.seq,
        },
    ]
}

fn delta_candidate_of(topic: &TopicRow) -> BbsDeltaCandidate {
    let status = topic_effective_status(topic);
    BbsDeltaCandidate {
        topic_id: topic.id.clone(),
        title: topic.title.clone(),
        status,
        lead_bot_id: topic.lead_bot_id.clone(),
        changed_seq: topic.changed_seq,
        summary: if topic.summary.is_empty() {
            topic.title.clone()
        } else {
            topic.summary.clone()
        },
        archived: topic.archived,
        has_needs_you: status == TopicStatus::NeedsYou,
        has_failed_or_blocked: matches!(status, TopicStatus::Failed | TopicStatus::Blocked),
        has_important_delivery: topic.last_delivery_id.is_some(),
    }
}

#[derive(Default)]
pub struct BoundChiefDelta {
    pub quoted: Vec<String>,
    pub basis: Vec<RowCheck>,
    pub changes: Vec<RowChange>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BbsToolKind {
    Inspect,
    Search,
}

pub fn definitions() -> Vec<(Definition, bool)> {
    vec![
        (bbs_tool_definition(BbsToolKind::Inspect), true),
        (bbs_tool_definition(BbsToolKind::Search), true),
    ]
}

pub fn tools(store: &ChannelsStore) -> Vec<Box<dyn Tool>> {
    [BbsToolKind::Inspect, BbsToolKind::Search]
        .into_iter()
        .map(|kind| {
            Box::new(BbsTool {
                kind,
                store: store.clone(),
            }) as Box<dyn Tool>
        })
        .collect()
}

fn bbs_tool_definition(kind: BbsToolKind) -> Definition {
    match kind {
        BbsToolKind::Inspect => Definition {
            name: "bbs_inspect".into(),
            description: "Request approval to read additional records of an authorized topic. \
                Use only when the attached BBS summary lacks a required detail."
                .into(),
            input_schema: bbs_inspect_schema().to_string(),
        },
        BbsToolKind::Search => Definition {
            name: "bbs_search".into(),
            description:
                "Searches authorized channel topics by keyword (lexical and CJK bigrams), \
                status, scope, or lead, or drains an omitted.cursor from a BBS delta."
                    .into(),
            input_schema: bbs_search_schema().to_string(),
        },
    }
}

struct BbsTool {
    kind: BbsToolKind,
    store: ChannelsStore,
}

#[async_trait]
impl Tool for BbsTool {
    fn definition(&self) -> Definition {
        bbs_tool_definition(self.kind)
    }

    async fn call(
        &self,
        caller: Caller<'_>,
        _: Option<&Credential>,
        arguments: &str,
    ) -> Result<String, ToolError> {
        let bot_id = BotId::new(caller.agent.as_str())
            .map_err(|_| ToolError::Refused("not_found".into()))?;
        let auth = self
            .store
            .load_auth_for_caller(caller.tenant, &bot_id)
            .await?;
        let snapshot_seq = self.store.load_bbs_head_seq(&BoardScope::Global).await?;
        let json = match self.kind {
            BbsToolKind::Inspect => {
                let input: BbsInspectInput = serde_json::from_str(arguments)
                    .map_err(|error| ToolError::Refused(format!("invalid_params: {error}")))?;
                let topic = self
                    .store
                    .load_topic(&input.topic_id)
                    .await?
                    .map(|r| r.value);
                let posts = match &topic {
                    Some(topic) => self.store.list_posts(&topic.id).await?,
                    None => Vec::new(),
                };
                let out = bbs_inspect(
                    &auth,
                    caller.tenant,
                    snapshot_seq,
                    topic.as_ref(),
                    &posts,
                    &input,
                )?;
                serde_json::to_string(&out)
            }
            BbsToolKind::Search => {
                let input: BbsSearchInput = serde_json::from_str(arguments)
                    .map_err(|error| ToolError::Refused(format!("invalid_params: {error}")))?;
                let topics = self.store.list_all_topics().await?;
                let snapshot = match &input.cursor {
                    Some(token) => match decode_cursor::<SnapshotOmittedCursor>(token) {
                        Ok(omitted) => self.store.load_snapshot(&omitted.snapshot_ref).await?,
                        Err(_) => None,
                    },
                    None => None,
                };
                let out = bbs_search(
                    &auth,
                    caller.tenant,
                    snapshot_seq,
                    &topics,
                    snapshot.as_ref(),
                    &input,
                )?;
                serde_json::to_string(&out)
            }
        };
        json.map_err(|error| ToolError::Failed(error.into()))
    }
}
