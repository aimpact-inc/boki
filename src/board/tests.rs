use super::*;
use tempfile::TempDir;

fn tenant(id: &str) -> TenantId {
    TenantId::new(id).unwrap()
}

fn bot(id: &str) -> BotId {
    BotId::new(id).unwrap()
}

fn person(id: &str) -> PersonId {
    PersonId::new(id).unwrap()
}

fn turn(id: &str) -> TurnId {
    TurnId::new(id).unwrap()
}

fn candidate(
    id: &str,
    status: TopicStatus,
    seq: u64,
    summary: &str,
    needs_you: bool,
    failed: bool,
    delivered: bool,
) -> BbsDeltaCandidate {
    BbsDeltaCandidate {
        topic_id: id.into(),
        title: format!("Title {id}"),
        status,
        lead_bot_id: bot("b-lead"),
        changed_seq: seq,
        summary: summary.into(),
        archived: status == TopicStatus::Archived,
        has_needs_you: needs_you,
        has_failed_or_blocked: failed,
        has_important_delivery: delivered,
    }
}

#[test]
fn delta_respects_dual_token_and_byte_caps_priority_order_and_utf8_boundaries() {
    // Pure Chinese 3-byte chars hit token cap before 8 KiB byte cap.
    let cjk_summary = "财".repeat(400);
    let cjk_items: Vec<BbsDeltaCandidate> = (1..=6)
        .map(|i| {
            candidate(
                &format!("t-{i}"),
                TopicStatus::Working,
                10 + i,
                &cjk_summary,
                false,
                false,
                true,
            )
        })
        .collect();
    let token_pages = build_bbs_delta(
        5,
        20,
        "snap-cjk",
        &cjk_items,
        &BTreeSet::new(),
        DeltaBudget::default(),
    );
    assert!(token_pages.len() > 1);
    for page in &token_pages {
        let block = render_trailing_data_block(page);
        assert!(block.len() <= MAX_DELTA_BYTES);
        assert!(estimate_tokens_conservative(&block) <= MAX_DELTA_TOKENS);
        assert!(std::str::from_utf8(block.as_bytes()).is_ok());
        let sum_by_prio: usize = page.omitted.by_priority.values().sum();
        assert_eq!(sum_by_prio, page.omitted.total);
    }

    // Byte cap triggers first when token budget is generous.
    let byte_budget = DeltaBudget {
        max_tokens: 100_000,
        max_bytes: 900,
    };
    let byte_pages = build_bbs_delta(
        0,
        20,
        "snap-bytes",
        &cjk_items,
        &BTreeSet::new(),
        byte_budget,
    );
    assert!(byte_pages.len() >= 6);
    assert_eq!(byte_pages[0].items.len(), 1);
    assert_eq!(
        byte_pages[0].items[0].summary,
        OVERSIZED_SUMMARY_PLACEHOLDER
    );

    // Five-tier priority ordering: NeedsYou > FailedBlocked > Queried > Delivered > Routine.
    let mixed = vec![
        candidate(
            "t-routine",
            TopicStatus::Working,
            11,
            "r",
            false,
            false,
            false,
        ),
        candidate(
            "t-deliv",
            TopicStatus::Resolved,
            12,
            "d",
            false,
            false,
            true,
        ),
        candidate(
            "t-queried",
            TopicStatus::Working,
            1,
            "q",
            false,
            false,
            false,
        ),
        candidate("t-failed", TopicStatus::Failed, 13, "f", false, true, false),
        candidate(
            "t-needs",
            TopicStatus::NeedsYou,
            14,
            "n",
            true,
            false,
            false,
        ),
    ];
    let queried = BTreeSet::from(["t-queried".to_owned()]);
    let pages = build_bbs_delta(
        10,
        20,
        "snap-prio",
        &mixed,
        &queried,
        DeltaBudget::default(),
    );
    assert_eq!(pages.len(), 1);
    let order: Vec<&str> = pages[0].items.iter().map(|i| i.topic_id.as_str()).collect();
    assert_eq!(
        order,
        ["t-needs", "t-failed", "t-queried", "t-deliv", "t-routine"]
    );

    // Omitted cursor drains ALL remaining items including IDs beyond OMITTED_TOPIC_IDS_LIMIT.
    let many: Vec<BbsDeltaCandidate> = (0..30)
        .map(|i| {
            candidate(
                &format!("topic-{i:02}"),
                TopicStatus::Working,
                100 + i,
                &"x".repeat(250),
                false,
                false,
                false,
            )
        })
        .collect();
    let small = DeltaBudget {
        max_tokens: 2_000,
        max_bytes: 1_500,
    };
    let pages = build_bbs_delta(50, 200, "snap-many", &many, &BTreeSet::new(), small);
    assert!(pages.len() > 2);
    assert!(pages[0].omitted.topic_ids_truncated > 0);
    assert!(pages[0].omitted.cursor.is_some());
    let seen_ids: BTreeSet<String> = pages
        .iter()
        .flat_map(|page| page.items.iter().map(|item| item.topic_id.clone()))
        .collect();
    assert_eq!(seen_ids.len(), 30);

    // Trailing data block leaves Message.text byte-for-byte unchanged (`I12`).
    let original_msg = "请总结本季报重点";
    let model_input = append_delta_after_message(original_msg, Some(&pages[0]));
    assert!(model_input.starts_with(original_msg));
    assert!(model_input.contains(DATA_BOUNDARY_NOTICE));
    assert_eq!(original_msg, "请总结本季报重点");
}

#[test]
fn chief_cursor_advances_only_after_final_page_and_preserves_retry_binding() {
    let mut cursor = ChiefCursor::new(tenant("t"), BoardScope::Global, bot("chief"));
    assert_eq!(cursor.begin_snapshot(50, "empty".into(), 0, 1), None);

    cursor = cursor.begin_snapshot(50, "snap-50".into(), 2, 1).unwrap();
    let (bound_p0, p0) = cursor.bind_page_turn(&turn("t1"), 1).unwrap();
    assert_eq!(p0, 0);
    assert_eq!(
        bound_p0.bind_page_turn(&turn("t-other"), 1),
        Err(ChiefCursorError::PageAlreadyInFlight)
    );
    // Failure releases binding without advancing page or observed_seq.
    let released = bound_p0.release_failed_turn(&turn("t1")).unwrap();
    assert_eq!(released.observed_seq, 0);
    assert_eq!(released.pending.as_ref().unwrap().next_page, 0);
    // Retry with same turn_id gets exact page 0 again.
    let (rebound, p0_retry) = released.bind_page_turn(&turn("t1"), 1).unwrap();
    assert_eq!(p0_retry, 0);
    // Confirming page 0 leaves observed_seq at 0 even if newer writes occurred at 51, 52.
    let after_p0 = rebound.confirm_page_delivered(&turn("t1"), 1).unwrap();
    assert_eq!(after_p0.observed_seq, 0);
    assert_eq!(after_p0.pending.as_ref().unwrap().next_page, 1);
    // Wrong assignment revision cannot confirm.
    let (bound_p1, p1) = after_p0.bind_page_turn(&turn("t2"), 1).unwrap();
    assert_eq!(p1, 1);
    assert_eq!(
        bound_p1.confirm_page_delivered(&turn("t2"), 2),
        Err(ChiefCursorError::AssignmentChanged)
    );
    // Confirming final page advances observed_seq to snapshot_seq (50, not live 52).
    let done = bound_p1.confirm_page_delivered(&turn("t2"), 1).unwrap();
    assert_eq!(done.observed_seq, 50);
    assert_eq!(done.pending, None);
}

#[test]
fn roles_lead_reassignment_cycle_guard_budget_and_similarity() {
    assert_eq!(
        audience_for_role(TopicRole::ChiefGlobalInquiry),
        Audience::DirectOwner
    );
    assert_eq!(
        audience_for_role(TopicRole::ChiefArbitration),
        Audience::Coordinated { is_lead: true }
    );
    assert_eq!(
        audience_for_role(TopicRole::TopicLead),
        Audience::Coordinated { is_lead: true }
    );
    assert_eq!(
        audience_for_role(TopicRole::Specialist),
        Audience::Coordinated { is_lead: false }
    );
    assert_eq!(authority_for_bot_message(), Authority::Bot);
    assert!(can_forward_bot_call(0));
    assert!(can_forward_bot_call(1));
    assert!(!can_forward_bot_call(BOT_CALLS_PER_POST));
    assert!(topic_budget_needs_you(80, 100));
    assert!(!topic_budget_needs_you(79, 100));
    assert!(topic_budget_exhausted(100, 100));
    assert_eq!(root_token_limit(Some(100), 70, 20), Some(50));
    assert_eq!(
        hashtags("Check #Q4_Plan and #q4_plan #alpha"),
        vec!["q4_plan", "alpha"]
    );

    let origins = topic_forward_origin_map(
        &[
            (
                turn("r-synth"),
                ForwardKind::Synthesis,
                Some("syn-1".into()),
            ),
            (turn("r-verify"), ForwardKind::Verify, Some("ver-1".into())),
            (turn("r-call"), ForwardKind::Call, None),
        ],
        &[(turn("r-ans-synth"), turn("r-synth"))],
    );
    assert!(!should_scan_mentions(&origins, &turn("r-synth")));
    assert!(!should_trigger_synthesis(&origins, &turn("r-ans-synth")));
    assert!(!should_scan_mentions(&origins, &turn("r-verify")));
    assert!(should_scan_mentions(&origins, &turn("r-call")));

    let worked = BTreeSet::from([bot("b-lead")]);
    assert_eq!(
        pick_verifier(
            &[bot("chief"), bot("b-lead"), bot("b-alt")],
            Some(&bot("chief")),
            &worked
        ),
        Some(bot("chief"))
    );

    assert_eq!(TOPIC_STALE_DAYS, 14);
    assert_eq!(
        stale_topic_ids(
            &[
                TopicRow {
                    id: "stale".into(),
                    channel_id: "g1".into(),
                    title: "S".into(),
                    tags: Vec::new(),
                    pinned: false,
                    archived: false,
                    lead_bot_id: bot("lead"),
                    lead_revision: 1,
                    budget: None,
                    budget_spent: 0,
                    created_at: 0,
                    updated_at: 10,
                    changed_seq: 1,
                    viewed_seq: 0,
                    to_main: false,
                    summary: String::new(),
                    conflict_or_anomaly: None,
                    last_delivery_id: None,
                    workers: Vec::new(),
                    decisions: Vec::new(),
                    bot_roots: BTreeMap::new(),
                },
                TopicRow {
                    id: "pinned".into(),
                    channel_id: "g1".into(),
                    title: "P".into(),
                    tags: Vec::new(),
                    pinned: true,
                    archived: false,
                    lead_bot_id: bot("lead"),
                    lead_revision: 1,
                    budget: None,
                    budget_spent: 0,
                    created_at: 0,
                    updated_at: 10,
                    changed_seq: 2,
                    viewed_seq: 0,
                    to_main: false,
                    summary: String::new(),
                    conflict_or_anomaly: None,
                    last_delivery_id: None,
                    workers: Vec::new(),
                    decisions: Vec::new(),
                    bot_roots: BTreeMap::new(),
                },
            ],
            10 + TOPIC_STALE_MS + 1,
        ),
        vec!["stale"]
    );

    let sim = similar_topics(
        &[SimilarTopicCandidate {
            topic_id: "t1".into(),
            title: "季度营收分析".into(),
            first_post: "分析季度营收和毛利率".into(),
            archived: true,
            at: 10,
        }],
        "季度营收分析报告",
    );
    assert_eq!(sim.len(), 1);
    assert_eq!(sim[0].topic_id, "t1");
}

#[test]
fn bbs_inspect_and_search_enforce_scope_cjk_pagination_and_omitted_drain() {
    let g1 = BoardScope::Channel {
        channel_id: "g1".into(),
    };
    let auth = BbsAuth {
        tenant: tenant("t1"),
        caller_bot_id: bot("chief"),
        authorized_scopes: BTreeSet::from([g1.clone()]),
    };
    let t_ok = TopicRow {
        id: "tp-1".into(),
        channel_id: "g1".into(),
        title: "季度财报核验".into(),
        tags: vec!["finance".into()],
        pinned: false,
        archived: false,
        lead_bot_id: bot("lead"),
        lead_revision: 1,
        budget: None,
        budget_spent: 0,
        created_at: 1,
        updated_at: 10,
        changed_seq: 10,
        viewed_seq: 0,
        to_main: false,
        summary: "利润率上涨".into(),
        conflict_or_anomaly: None,
        last_delivery_id: None,
        workers: Vec::new(),
        decisions: Vec::new(),
        bot_roots: BTreeMap::new(),
    };
    let t_arch = TopicRow {
        id: "tp-arch".into(),
        archived: true,
        changed_seq: 11,
        summary: "归档财报".into(),
        ..t_ok.clone()
    };
    let t_other = TopicRow {
        id: "tp-secret".into(),
        channel_id: "g2".into(),
        ..t_ok.clone()
    };

    // Cross-tenant and unauthorized channel return NotFound.
    assert!(matches!(
        bbs_inspect(
            &auth,
            &tenant("t2"),
            20,
            Some(&t_ok),
            &[],
            &BbsInspectInput {
                topic_id: "tp-1".into(),
                since_seq: None,
                cursor: None,
                max_bytes: None,
            },
        ),
        Err(ChannelError::NotFound)
    ));
    assert!(matches!(
        bbs_inspect(
            &auth,
            &tenant("t1"),
            20,
            Some(&t_other),
            &[],
            &BbsInspectInput {
                topic_id: "tp-secret".into(),
                since_seq: None,
                cursor: None,
                max_bytes: None,
            },
        ),
        Err(ChannelError::NotFound)
    ));

    // bbs_inspect pagination concatenation equals full read.
    let posts: Vec<TopicPostRecord> = (1..=6)
        .map(|seq| TopicPostRecord {
            seq,
            action_id: format!("a-{seq}"),
            topic_id: "tp-1".into(),
            author: "user".into(),
            kind: TopicPostKind::Post,
            text: "数据".repeat(80),
            mentions: Vec::new(),
            targets: Vec::new(),
            tags: Vec::new(),
            at: seq,
            ref_seq: None,
            bot_calls_used: 0,
            delivered: true,
        })
        .collect();
    let mut collected = Vec::new();
    let mut cursor = None;
    loop {
        let page = bbs_inspect(
            &auth,
            &tenant("t1"),
            10,
            Some(&t_ok),
            &posts,
            &BbsInspectInput {
                topic_id: "tp-1".into(),
                since_seq: None,
                cursor: cursor.clone(),
                max_bytes: Some(INSPECT_MIN_BYTES),
            },
        )
        .unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= INSPECT_MIN_BYTES);
        collected.extend(page.items.into_iter().map(|p| p.seq));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(collected, vec![1, 2, 3, 4, 5, 6]);

    let mut large = posts.clone();
    large[0].text = "证".repeat(10000);
    let page = bbs_inspect(
        &auth,
        &tenant("t1"),
        10,
        Some(&t_ok),
        &large,
        &BbsInspectInput {
            topic_id: "tp-1".into(),
            since_seq: None,
            cursor: None,
            max_bytes: None,
        },
    )
    .unwrap();
    assert!(serde_json::to_vec(&page).unwrap().len() <= INSPECT_MAX_BYTES);
    assert_eq!(page.items[0].record["reference"], true);
    assert!(page.next_cursor.is_some());
    // CJK 2-gram and 1-char fallback; archived excluded by default.
    let topics = [t_ok.clone(), t_arch.clone(), t_other];
    let hit_bigram = bbs_search(
        &auth,
        &tenant("t1"),
        20,
        &topics,
        None,
        &BbsSearchInput {
            query: Some("财报".into()),
            scope: None,
            status: None,
            lead_bot_id: None,
            include_archived: None,
            limit: None,
            cursor: None,
        },
    )
    .unwrap();
    assert_eq!(
        hit_bigram
            .matches
            .iter()
            .map(|m| m.topic_id.as_str())
            .collect::<Vec<_>>(),
        vec!["tp-1"]
    );
    let hit_with_arch = bbs_search(
        &auth,
        &tenant("t1"),
        20,
        &topics,
        None,
        &BbsSearchInput {
            query: Some("报".into()),
            scope: None,
            status: None,
            lead_bot_id: None,
            include_archived: Some(true),
            limit: None,
            cursor: None,
        },
    )
    .unwrap();
    assert_eq!(hit_with_arch.matches.len(), 2);

    // Drain omitted.cursor including an archived entry.
    let cands = vec![
        candidate(
            "tp-1",
            TopicStatus::Working,
            10,
            &"a".repeat(300),
            false,
            false,
            true,
        ),
        candidate(
            "tp-arch",
            TopicStatus::Archived,
            11,
            &"b".repeat(300),
            false,
            false,
            false,
        ),
    ];
    let pages = build_bbs_delta(
        0,
        20,
        "snap-drain",
        &cands,
        &BTreeSet::new(),
        DeltaBudget {
            max_tokens: 2_000,
            max_bytes: 900,
        },
    );
    assert_eq!(pages.len(), 2);
    let snapshot = PersistedBbsSnapshot {
        snapshot_ref: "snap-drain".into(),
        tenant: tenant("t1"),
        scope: g1,
        chief_bot_id: bot("chief"),
        assignment_revision: 1,
        since_seq: 0,
        snapshot_seq: 20,
        pages: pages.clone(),
    };
    let drained = bbs_search(
        &auth,
        &tenant("t1"),
        20,
        &topics,
        Some(&snapshot),
        &BbsSearchInput {
            query: None,
            scope: None,
            status: None,
            lead_bot_id: None,
            include_archived: None,
            limit: None,
            cursor: pages[0].omitted.cursor.clone(),
        },
    )
    .unwrap();
    assert_eq!(drained.matches.len(), 1);
    assert_eq!(drained.matches[0].topic_id, "tp-arch");
    assert!(drained.matches[0].archived);
}

#[tokio::test]
async fn sqlite_store_allocates_bbs_seq_and_enforces_lead_and_cursor_cas() {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(SqliteStore::open(&dir.path().join("host.sqlite")).unwrap());
    let gs = ChannelsStore::new(store, tenant("local"));
    let scope = BoardScope::Channel {
        channel_id: "g1".into(),
    };

    // Optional Chief assignment can be disabled (`bot_id: None`).
    let assignment = ChiefAssignment {
        tenant: tenant("local"),
        scope: scope.clone(),
        bot_id: None,
        revision: 1,
        assigned_by: person("owner"),
        assigned_at: 100,
    };
    gs.save_chief_assignment(&assignment, None).await.unwrap();
    let loaded = gs.load_chief_assignment(&scope).await.unwrap().unwrap();
    assert_eq!(loaded.value.bot_id, None);

    // bbs_seq allocates monotonically inside SQLite commit-order lock row.
    let topic = TopicRow {
        id: "tp-1".into(),
        channel_id: "g1".into(),
        title: "T".into(),
        tags: Vec::new(),
        pinned: false,
        archived: false,
        lead_bot_id: bot("lead-a"),
        lead_revision: 1,
        budget: None,
        budget_spent: 0,
        created_at: 10,
        updated_at: 10,
        changed_seq: 0,
        viewed_seq: 0,
        to_main: false,
        summary: String::new(),
        conflict_or_anomaly: None,
        last_delivery_id: None,
        workers: Vec::new(),
        decisions: Vec::new(),
        bot_roots: BTreeMap::new(),
    };
    let post = TopicPostRecord {
        seq: 0,
        action_id: "a1".into(),
        topic_id: "tp-1".into(),
        author: "user".into(),
        kind: TopicPostKind::Post,
        text: "hi".into(),
        mentions: Vec::new(),
        targets: vec![bot("lead-a")],
        tags: Vec::new(),
        at: 20,
        ref_seq: None,
        bot_calls_used: 0,
        delivered: false,
    };
    let (seq1, t1, _) = gs
        .record_topic_post(&scope, &topic, post.clone())
        .await
        .unwrap();
    assert_eq!(seq1, 1);
    assert_eq!(t1.changed_seq, 1);

    let lead = bot("lead-a");
    let first = turn("first");
    let late = turn("late");
    let grants = [&first, &late]
        .into_iter()
        .map(|root| {
            let dispatch = LeadDispatch {
                topic_id: "tp-1".into(),
                bot_id: lead.clone(),
                lead_revision: 1,
                delivery_id: root.to_string(),
                published: false,
            };
            json_change(
                LEAD_DISPATCH_AREA,
                root.to_string(),
                None,
                &dispatch,
                Vec::new(),
            )
            .unwrap()
        })
        .collect();
    write_rows(&*gs.store, &gs.tenant, vec![], grants)
        .await
        .unwrap();
    let follow_up = byok_bot_collaboration::rules::Turn {
        id: turn("child"),
        thread: byok_bot_collaboration::ThreadId::new("worker").unwrap(),
        root: first.clone(),
        ordinal: 1,
        authority: Authority::Bot,
        audience: audience_for_role(TopicRole::Specialist),
        work_class: byok_bot_collaboration::rules::WorkClass::Required,
        source: byok_bot_collaboration::rules::Source::Event {
            request: "more".into(),
        },
    };
    assert!(matches!(
        gs.lead_answer(
            &first,
            &lead,
            "interim",
            &[byok_bot_collaboration::rules::Row::Turn(follow_up)],
            29
        )
        .await
        .unwrap(),
        LeadAnswer::EvidenceOnly
    ));
    let LeadAnswer::Publish(changes) = gs
        .lead_answer(&first, &lead, "delivered", &[], 30)
        .await
        .unwrap()
    else {
        panic!()
    };
    write_rows(&*gs.store, &gs.tenant, vec![], changes)
        .await
        .unwrap();
    assert!(matches!(
        gs.lead_answer(&first, &lead, "delivered", &[], 31)
            .await
            .unwrap(),
        LeadAnswer::EvidenceOnly
    ));

    let LeadAnswer::Publish(stale) = gs
        .lead_answer(&late, &lead, "delivered", &[], 32)
        .await
        .unwrap()
    else {
        panic!()
    };
    let reassigned = gs
        .reassign_topic_lead("tp-1", bot("lead-b"), 1, 40)
        .await
        .unwrap();
    assert_eq!(reassigned.lead_revision, 2);
    assert_eq!(reassigned.summary, "delivered");
    assert_eq!(reassigned.last_delivery_id.as_deref(), Some("first"));
    assert!(matches!(
        write_rows(&*gs.store, &gs.tenant, vec![], stale).await,
        Err(StoreError::Conflict)
    ));
    // Returning to the same Bot does not restore an earlier assignment.
    gs.reassign_topic_lead("tp-1", lead.clone(), 2, 50)
        .await
        .unwrap();
    assert!(matches!(
        gs.lead_answer(&late, &lead, "delivered", &[], 51)
            .await
            .unwrap(),
        LeadAnswer::EvidenceOnly
    ));

    // Concurrent ChiefCursor CAS rejects stale store revision without regressing observed_seq.
    let cur = gs.load_chief_cursor(&scope, &bot("chief")).await.unwrap();
    let next = cur
        .value
        .begin_snapshot(5, "s-5".into(), 1, 1)
        .unwrap()
        .bind_page_turn(&turn("t1"), 1)
        .unwrap()
        .0
        .confirm_page_delivered(&turn("t1"), 1)
        .unwrap();
    gs.save_chief_cursor_cas(&next, None).await.unwrap();
    assert!(matches!(
        gs.save_chief_cursor_cas(&cur.value, None).await,
        Err(ChannelError::Store(StoreError::Conflict))
    ));
    let persisted = gs.load_chief_cursor(&scope, &bot("chief")).await.unwrap();
    assert_eq!(persisted.value.observed_seq, 5);
}

#[tokio::test]
async fn bbs_tool_and_chief_delta_binding_enforce_scope_and_i12() {
    use byok_bot_collaboration::rules::{Message, Title};
    use byok_bot_collaboration::store::{Call, Intent};
    use byok_host::extensions::Caller;
    use byok_kernel::{AgentId, AttemptId, RunId};

    let dir = TempDir::new().unwrap();
    let store = Arc::new(SqliteStore::open(&dir.path().join("host.sqlite")).unwrap());
    let tenant = tenant("local");
    let gs = ChannelsStore::new(store.clone(), tenant.clone());
    let g1 = ChannelRow {
        id: "g1".into(),
        name: "Macro".into(),
        announcement: String::new(),
        archived: false,
        created_at: 1,
        updated_at: 1,
    };
    let g2 = ChannelRow {
        id: "g2".into(),
        name: "Private".into(),
        announcement: String::new(),
        archived: false,
        created_at: 1,
        updated_at: 1,
    };
    gs.save_channel(&g1, None).await.unwrap();
    gs.save_channel(&g2, None).await.unwrap();

    let chief_assignment = ChiefAssignment {
        tenant: tenant.clone(),
        scope: BoardScope::Channel {
            channel_id: "g1".into(),
        },
        bot_id: Some(bot("chief")),
        revision: 1,
        assigned_by: person("owner"),
        assigned_at: 10,
    };
    gs.save_chief_assignment(&chief_assignment, None)
        .await
        .unwrap();

    let make_topic = |id: &str, channel_id: &str, summary: &str| TopicRow {
        id: id.into(),
        channel_id: channel_id.into(),
        title: format!("Title {id}"),
        tags: Vec::new(),
        pinned: false,
        archived: false,
        lead_bot_id: bot("lead"),
        lead_revision: 1,
        budget: None,
        budget_spent: 0,
        created_at: 10,
        updated_at: 10,
        changed_seq: 0,
        viewed_seq: 0,
        to_main: false,
        summary: summary.into(),
        conflict_or_anomaly: None,
        last_delivery_id: None,
        workers: Vec::new(),
        decisions: Vec::new(),
        bot_roots: BTreeMap::new(),
    };
    let make_post = |action_id: &str, topic_id: &str, text: &str| TopicPostRecord {
        seq: 0,
        action_id: action_id.into(),
        topic_id: topic_id.into(),
        author: "user".into(),
        kind: TopicPostKind::Post,
        text: text.into(),
        mentions: Vec::new(),
        targets: vec![bot("lead")],
        tags: Vec::new(),
        at: 20,
        ref_seq: None,
        bot_calls_used: 0,
        delivered: false,
    };
    gs.record_topic_post(
        &BoardScope::Global,
        &make_topic("tp-1", "g1", "季度营收分析"),
        make_post("act-1", "tp-1", "分析营收"),
    )
    .await
    .unwrap();
    gs.record_topic_post(
        &BoardScope::Global,
        &make_topic("tp-2", "g2", "机密并购"),
        make_post("act-2", "tp-2", "绝密"),
    )
    .await
    .unwrap();

    let tools = tools(&gs);
    let inspect_tool = &tools[0];
    let search_tool = &tools[1];
    let agent = AgentId::new("chief").unwrap();
    let run = RunId::new("run-1").unwrap();
    let attempt = AttemptId::new("att-1").unwrap();
    let caller = Caller {
        tenant: &tenant,
        agent: &agent,
        run: &run,
        attempt: &attempt,
    };
    let ok = inspect_tool
        .call(caller, None, r#"{"topic_id":"tp-1"}"#)
        .await
        .unwrap();
    let ok_json: Value = serde_json::from_str(&ok).unwrap();
    assert_eq!(ok_json["topic"]["id"], "tp-1");
    assert!(matches!(
        inspect_tool
            .call(caller, None, r#"{"topic_id":"tp-2"}"#)
            .await,
        Err(ToolError::Refused(_))
    ));
    let found = search_tool
        .call(caller, None, r#"{"query":"营收"}"#)
        .await
        .unwrap();
    let found_json: Value = serde_json::from_str(&found).unwrap();
    assert_eq!(found_json["matches"].as_array().unwrap().len(), 1);
    assert_eq!(found_json["matches"][0]["topic_id"], "tp-1");
    let outsider_agent = AgentId::new("outsider").unwrap();
    let outsider = Caller {
        tenant: &tenant,
        agent: &outsider_agent,
        run: &run,
        attempt: &attempt,
    };
    assert!(matches!(
        inspect_tool
            .call(outsider, None, r#"{"topic_id":"tp-1"}"#)
            .await,
        Err(ToolError::Refused(_))
    ));

    // Action idempotency lookup finds persisted post in O(1).
    let by_action = gs.find_post_by_action("act-1").await.unwrap().unwrap();
    assert_eq!(by_action.value.topic_id, "tp-1");

    // Chief delta binds onto main thread message as quoted data while Message.text stays intact.
    use byok_bot_collaboration::store::Bots;
    use byok_host::runs::Runs;
    use byok_store::FileBlobs;
    use byok_store::blobs::Limits as BlobLimits;

    let blobs = FileBlobs::open(
        &dir.path().join("blobs"),
        BlobLimits {
            blob: 1024 * 1024,
            tenant: 4 * 1024 * 1024,
            uploads: 4,
        },
    )
    .unwrap();
    let bots = Bots::new(Runs::alone(store.clone(), Arc::new(blobs)));
    let main_id = ThreadId::new("main-chief").unwrap();
    let make_bot = Call::of_host(Intent::CreateBot {
        bot: bot("chief"),
        main: main_id.clone(),
        title: Title::new("Chief").unwrap(),
    });
    bots.execute(&tenant, &make_bot, 1).await.unwrap();

    let t1 = turn("chief-turn-1");
    // Worker thread receives no BBS delta.
    let empty = gs
        .prepare_chief_delta(&bot("chief"), false, &t1, 30)
        .await
        .unwrap();
    assert!(empty.quoted.is_empty());

    let delta = gs
        .prepare_chief_delta(&bot("chief"), true, &t1, 30)
        .await
        .unwrap();
    assert_eq!(delta.quoted.len(), 1);
    assert!(delta.quoted[0].contains("<bbs_delta>"));
    assert!(delta.quoted[0].contains("tp-1"));
    assert!(!delta.quoted[0].contains("tp-2"));

    let original_text = "请汇报最新进展";
    let send = Call::of_host(Intent::Send {
        thread: main_id,
        new: t1.clone(),
        sender: "owner".into(),
        audience: Audience::DirectOwner,
        message: Message {
            id: t1.to_string(),
            text: original_text.into(),
            quoted: delta.quoted.clone(),
            images: Vec::new(),
            received_at: 30,
        },
        coalesce: None,
    });
    bots.execute(&tenant, &send, 30).await.unwrap();
    let stored_turn = bots.turn(&tenant, &t1).await.unwrap().unwrap();
    if let byok_bot_collaboration::rules::Source::Owner { messages, .. } = stored_turn.source {
        assert_eq!(messages[0].text, original_text);
        assert_eq!(messages[0].quoted, delta.quoted);
    } else {
        panic!("expected Owner source");
    }

    // Release un-ended turn leaves observed_seq at 0 for retry.
    write_rows(&*gs.store, &tenant, delta.basis, delta.changes)
        .await
        .unwrap();
    let bound = gs
        .load_chief_cursor(&chief_assignment.scope, &bot("chief"))
        .await
        .unwrap();
    let released = bound.value.release_failed_turn(&t1).unwrap();
    gs.save_chief_cursor_cas(&released, Some(bound.revision))
        .await
        .unwrap();
    let cur = gs
        .load_chief_cursor(
            &BoardScope::Channel {
                channel_id: "g1".into(),
            },
            &bot("chief"),
        )
        .await
        .unwrap();
    assert_eq!(cur.value.observed_seq, 0);
    assert_eq!(cur.value.pending.as_ref().unwrap().in_flight_turn_id, None);
    assert_eq!(gs.list_pending_chief_cursors().await.unwrap().len(), 1);
}

/// Rooms were called groups when the first ones were stored. These names stay in the store.
#[test]
fn channels_stored_as_groups_still_open() {
    let scope = json!({"kind": "group", "group_id": "team"});
    let team = BoardScope::from_channel_id("team").unwrap();
    assert_eq!(
        serde_json::from_value::<BoardScope>(scope.clone()).unwrap(),
        team
    );
    assert_eq!(serde_json::to_value(&team).unwrap(), scope);
    assert_eq!(team.key(), "group:team");
    assert_eq!(CHANNEL_AREA, "boki.group");
    let topic: TopicRow = serde_json::from_value(json!({
        "id": "t1", "groupId": "team", "title": "Prices", "pinned": false, "archived": false,
        "leadBotId": "lead", "leadRevision": 1, "budget": null, "budgetSpent": 0,
        "createdAt": 1, "updatedAt": 1, "changedSeq": 1, "viewedSeq": 0, "toMain": false,
    }))
    .unwrap();
    assert_eq!(topic.channel_id, "team");
    assert_eq!(serde_json::to_value(&topic).unwrap()["groupId"], "team");
}
