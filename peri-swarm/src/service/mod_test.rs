use super::*;

#[derive(Debug, Deserialize, Serialize)]
struct PatchBody {
    #[serde(default)]
    prompt_cache_options: UpdateField<PromptCacheOptions>,
    #[serde(default)]
    metadata: UpdateField<BTreeMap<String, String>>,
}

#[test]
fn update_field_distinguishes_absent_null_and_value() {
    let absent: PatchBody = serde_json::from_str("{}").expect("absent");
    assert!(absent.prompt_cache_options.is_keep());
    assert!(absent.metadata.is_keep());

    let cleared: PatchBody =
        serde_json::from_str(r#"{"prompt_cache_options": null, "metadata": null}"#)
            .expect("cleared");
    assert_eq!(cleared.prompt_cache_options, UpdateField::Clear);
    assert_eq!(cleared.metadata, UpdateField::Clear);

    let set: PatchBody = serde_json::from_str(
        r#"{"prompt_cache_options": {"ttl": "12h"}, "metadata": {"team": "x"}}"#,
    )
    .expect("set");
    assert_eq!(
        set.prompt_cache_options,
        UpdateField::Set(PromptCacheOptions::new(
            crate::domain::PromptCacheTtl::TwelveHours
        ))
    );
    assert_eq!(
        set.metadata,
        UpdateField::Set([("team".to_owned(), "x".to_owned())].into())
    );
}

#[test]
fn a_kept_update_field_is_omitted_and_a_cleared_one_is_null() {
    #[derive(Serialize)]
    struct Patch<'a> {
        #[serde(skip_serializing_if = "UpdateField::is_keep")]
        prompt_cache_options: &'a UpdateField<PromptCacheOptions>,
    }

    let keep = Patch {
        prompt_cache_options: &UpdateField::Keep,
    };
    assert_eq!(
        serde_json::to_value(keep).expect("serialize"),
        serde_json::json!({})
    );

    let clear = Patch {
        prompt_cache_options: &UpdateField::Clear,
    };
    assert_eq!(
        serde_json::to_value(clear).expect("serialize"),
        serde_json::json!({ "prompt_cache_options": null })
    );

    let set = Patch {
        prompt_cache_options: &UpdateField::Set(PromptCacheOptions::new(
            crate::domain::PromptCacheTtl::ThirtyMinutes,
        )),
    };
    assert_eq!(
        serde_json::to_value(set).expect("serialize"),
        serde_json::json!({ "prompt_cache_options": { "ttl": "30m" } })
    );
}

fn create_command(
    metadata: UpdateField<BTreeMap<String, String>>,
    prompt_cache_options: UpdateField<PromptCacheOptions>,
) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: LogicalId::parse("agent-attach").expect("logical id"),
        cwd: std::path::PathBuf::from("/tmp"),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata,
        prompt_cache_options,
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment: EnvironmentKind::None,
        environment_id: None,
        vault_ids: crate::vaults::session::VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

#[test]
fn create_attach_only_conflicts_on_an_explicit_different_value() {
    let stored_metadata: BTreeMap<String, String> =
        [("team".to_owned(), "alpha".to_owned())].into();
    let stored_cache_value = PromptCacheOptions::new(crate::domain::PromptCacheTtl::TwelveHours);
    let stored_cache = Some(stored_cache_value);

    let omitted = create_command(UpdateField::Keep, UpdateField::Keep);
    assert!(!omitted.metadata_conflicts_with(&stored_metadata));
    assert!(!omitted.prompt_cache_options_conflict_with(&stored_cache));
    assert!(omitted.metadata_for_new_row().is_empty());
    assert_eq!(omitted.prompt_cache_options_for_new_row(), None);

    let same = create_command(
        UpdateField::Set(stored_metadata.clone()),
        UpdateField::Set(stored_cache_value),
    );
    assert!(!same.metadata_conflicts_with(&stored_metadata));
    assert!(!same.prompt_cache_options_conflict_with(&stored_cache));

    let different = create_command(
        UpdateField::Set([("team".to_owned(), "beta".to_owned())].into()),
        UpdateField::Set(PromptCacheOptions::new(
            crate::domain::PromptCacheTtl::ThirtyMinutes,
        )),
    );
    assert!(different.metadata_conflicts_with(&stored_metadata));
    assert!(different.prompt_cache_options_conflict_with(&stored_cache));

    // Explicit `{}`/`null` assert "unset" and conflict with a stored value.
    let cleared = create_command(UpdateField::Clear, UpdateField::Clear);
    assert!(cleared.metadata_conflicts_with(&stored_metadata));
    assert!(cleared.prompt_cache_options_conflict_with(&stored_cache));
    assert!(cleared.metadata_for_new_row().is_empty());
    assert_eq!(cleared.prompt_cache_options_for_new_row(), None);

    // The same explicit empties match a session that has no value.
    assert!(!cleared.metadata_conflicts_with(&BTreeMap::new()));
    assert!(!cleared.prompt_cache_options_conflict_with(&None));
}

#[cfg(feature = "rivet")]
#[test]
fn create_action_keeps_omission_across_the_actor_boundary() {
    let keep = create_command(UpdateField::Keep, UpdateField::Keep);
    let action = crate::actor::swarm::Create {
        logical_id: keep.logical_id.as_str().to_owned(),
        cwd: keep.cwd.to_string_lossy().into_owned(),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: keep.metadata,
        prompt_cache_options: keep.prompt_cache_options,
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment: EnvironmentKind::None,
        environment_id: None,
        vault_ids: crate::vaults::session::VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    };
    let encoded = serde_json::to_value(&action).expect("serialize");
    assert!(
        encoded.get("metadata").is_none() && encoded.get("promptCacheOptions").is_none(),
        "a kept create field must be omitted, not `null`: {encoded}"
    );
    let decoded: crate::actor::swarm::Create =
        serde_json::from_value(encoded).expect("deserialize");
    assert!(decoded.metadata.is_keep());
    assert!(decoded.prompt_cache_options.is_keep());

    let cleared = create_command(UpdateField::Clear, UpdateField::Clear);
    let action = crate::actor::swarm::Create {
        logical_id: cleared.logical_id.as_str().to_owned(),
        cwd: cleared.cwd.to_string_lossy().into_owned(),
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        metadata: cleared.metadata,
        prompt_cache_options: cleared.prompt_cache_options,
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment: EnvironmentKind::None,
        environment_id: None,
        vault_ids: crate::vaults::session::VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    };
    let encoded = serde_json::to_value(&action).expect("serialize");
    assert_eq!(encoded["metadata"], serde_json::Value::Null);
    assert_eq!(encoded["promptCacheOptions"], serde_json::Value::Null);
    let decoded: crate::actor::swarm::Create =
        serde_json::from_value(encoded).expect("deserialize");
    assert_eq!(decoded.metadata, UpdateField::Clear);
    assert_eq!(decoded.prompt_cache_options, UpdateField::Clear);
}

#[test]
fn project_session_normalizes_legacy_none_environment_and_official_defaults() {
    let row = crate::store::SwarmSessionRow {
        logical_id: "agent-legacy".to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-000000000001".to_owned(),
        actor_key: "agent/agent-legacy".to_owned(),
        cwd: "/tmp".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: crate::domain::SessionAgentAttributes::default(),
        // Old rows stored the logical id even for `none`.
        environment: crate::domain::EnvironmentRef {
            kind: EnvironmentKind::None,
            id: Some("agent-legacy".to_owned()),
        },
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    };
    let view = project_session(&row, None, false, None, Vec::new(), Vec::new());
    let value = serde_json::to_value(&view).expect("serialize");
    assert_eq!(value["environment"], serde_json::json!({ "type": "none" }));
    assert!(value["environment"].get("id").is_none(), "{value}");
    assert_eq!(value["required_actions"], serde_json::json!([]));
    assert_eq!(value["vault_ids"], serde_json::json!([]));
    assert_eq!(value["usage"], serde_json::Value::Null);
    assert_eq!(value["error"], serde_json::Value::Null);
    // The persisted RFC3339 strings project to official snake_case Unix
    // seconds; the camelCase spellings are gone.
    assert_eq!(value["created_at"], serde_json::json!(1_767_225_600));
    assert_eq!(value["last_active_at"], serde_json::json!(1_767_225_600));
    assert!(value.get("createdAt").is_none(), "{value}");
    assert!(value.get("lastActivityAt").is_none(), "{value}");
}

#[test]
fn a_current_approval_projects_requires_action_and_the_official_item() {
    let row = crate::store::SwarmSessionRow {
        logical_id: "agent-live".to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-000000000002".to_owned(),
        actor_key: "agent/agent-live".to_owned(),
        cwd: "/tmp".to_owned(),
        state: SessionState::Running,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: crate::domain::SessionAgentAttributes::default(),
        environment: crate::domain::EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 3,
    };
    let action = serde_json::json!({
        "type": "mcp_approval_request",
        "id": "appr_1",
        "server_label": "server-a",
        "name": "search",
        "arguments": {},
    });
    let view = project_session(&row, None, false, None, vec![action.clone()], Vec::new());
    assert_eq!(view.status, crate::domain::SessionStatus::RequiresAction);
    assert_eq!(view.required_actions, vec![action]);
    // Settled: the same row without a current action is in_progress.
    assert_eq!(
        project_session(&row, None, false, None, Vec::new(), Vec::new()).status,
        crate::domain::SessionStatus::InProgress
    );
}

#[tokio::test]
async fn replay_folds_approval_rows_and_never_revives_a_settled_action() {
    let store: Arc<dyn crate::store::SwarmStore> = Arc::new(crate::store::MemorySwarmStore::new());
    let row = crate::store::SwarmSessionRow {
        logical_id: "agent-replay".to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-000000000003".to_owned(),
        actor_key: "agent/agent-replay".to_owned(),
        cwd: "/tmp".to_owned(),
        state: SessionState::Running,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: crate::domain::SessionAgentAttributes::default(),
        environment: crate::domain::EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    };
    store
        .swarm_upsert_session(row.clone())
        .await
        .expect("session row");
    for (seq, payload) in [
        (
            1,
            serde_json::json!({
                "type": "mcp_approval_request",
                "state": "pending",
                "requestId": "appr_1",
                "turnId": "turn_1",
                "serverLabel": "server-a",
                "name": "search",
                "arguments": {},
            }),
        ),
        (
            2,
            serde_json::json!({
                "type": "mcp_approval_request",
                "state": "settled",
                "requestId": "appr_1",
                "decision": "deny",
                "reason": "answered",
            }),
        ),
    ] {
        store
            .swarm_append_item(crate::store::SwarmItemRow {
                logical_id: "agent-replay".to_owned(),
                seq,
                item_id: format!("itim_approval_{seq}"),
                kind: crate::domain::ItemKind::Approval,
                source: crate::domain::ItemSource::root(),
                payload,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                truncated: false,
            })
            .await
            .expect("item");
    }
    let events = replay_backlog(&*store, &row, EventCursor::after(0), true)
        .await
        .expect("replay");
    let snapshots: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(official)
                if official.event_type() == "agent.session.requires_action" =>
            {
                match official {
                    crate::domain::OfficialEvent::RequiresAction { event_id, session } => {
                        Some((event_id.clone(), session.required_actions.clone()))
                    }
                    _ => None,
                }
            }
            _ => None,
        })
        .collect();
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0].0, "evt_item_1_requires_action");
    assert_eq!(snapshots[0].1.len(), 1);
    assert_eq!(snapshots[0].1[0]["request_id"], "appr_1");
    assert_eq!(snapshots[0].1[0]["turn_id"], "turn_1");
    assert_eq!(snapshots[0].1[0]["request"]["type"], "mcp_tool_call");
    assert_eq!(snapshots[0].1[0]["request"]["server_label"], "server-a");
    assert_eq!(snapshots[0].1[0]["request"]["name"], "search");
    // The settlement row republishes an empty set: the action is gone and
    // cannot be revived by replaying its opening row.
    assert_eq!(snapshots[1].0, "evt_item_2_requires_action");
    assert!(snapshots[1].1.is_empty());
}

fn orphan_row(logical_id: &str) -> crate::store::SwarmSessionRow {
    crate::store::SwarmSessionRow {
        logical_id: logical_id.to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-00000000000a".to_owned(),
        actor_key: format!("agent/{logical_id}"),
        cwd: "/tmp".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: crate::domain::SessionAgentAttributes::default(),
        environment: crate::domain::EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

async fn append_pending_approval(store: &dyn crate::store::SwarmStore, logical_id: &str) {
    store
        .swarm_append_item(crate::store::SwarmItemRow {
            logical_id: logical_id.to_owned(),
            seq: 1,
            item_id: "itim_approval_pending".to_owned(),
            kind: crate::domain::ItemKind::Approval,
            source: crate::domain::ItemSource::root(),
            payload: serde_json::json!({
                "type": "mcp_approval_request",
                "state": "pending",
                "requestId": "appr_orphan",
                "turnId": "turn_orphan",
                "turnRequestId": "prompt-orphan",
                "serverLabel": "server-a",
                "name": "search",
                "arguments": {},
            }),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            truncated: false,
        })
        .await
        .expect("pending item");
}

async fn settled_reason(
    store: &dyn crate::store::SwarmStore,
    logical_id: &str,
) -> Vec<serde_json::Value> {
    store
        .swarm_items_after(logical_id, 1, 10)
        .await
        .expect("items")
        .into_iter()
        .filter(|item| item.kind == crate::domain::ItemKind::Approval)
        .map(|item| item.payload)
        .collect()
}

#[tokio::test]
async fn recovery_settles_orphan_approvals_and_replay_stops_projecting_them() {
    let store: Arc<dyn crate::store::SwarmStore> = Arc::new(crate::store::MemorySwarmStore::new());
    let row = orphan_row("agent-orphan");
    store.swarm_upsert_session(row.clone()).await.expect("row");
    append_pending_approval(store.as_ref(), &row.logical_id).await;

    assert_eq!(
        settle_orphan_approvals(store.as_ref(), &row.logical_id)
            .await
            .expect("settle"),
        1
    );
    let settlements = settled_reason(store.as_ref(), &row.logical_id).await;
    assert_eq!(settlements.len(), 1);
    assert_eq!(settlements[0]["state"], "settled");
    assert_eq!(settlements[0]["reason"], "turn_ended");
    assert!(settlements[0]["decision"].is_null());

    // Idempotent: the settlement row is the new fold fact.
    assert_eq!(
        settle_orphan_approvals(store.as_ref(), &row.logical_id)
            .await
            .expect("second settle"),
        0
    );

    let events = replay_backlog(&*store, &row, EventCursor::after(0), false)
        .await
        .expect("replay");
    let projected: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::Official(official)
                if official.event_type() == "agent.session.requires_action" =>
            {
                match official {
                    crate::domain::OfficialEvent::RequiresAction { session, .. } => {
                        Some(session.required_actions.clone())
                    }
                    _ => None,
                }
            }
            _ => None,
        })
        .collect();
    assert_eq!(projected.len(), 2);
    assert_eq!(projected[0].len(), 1);
    assert!(projected.last().expect("last snapshot").is_empty());
}

#[tokio::test]
async fn recovery_marks_orphan_approvals_actor_lost_while_the_turn_is_open() {
    let store: Arc<dyn crate::store::SwarmStore> = Arc::new(crate::store::MemorySwarmStore::new());
    let row = orphan_row("agent-orphan-open");
    store.swarm_upsert_session(row.clone()).await.expect("row");
    store
        .swarm_upsert_turn(crate::store::SwarmTurnRow {
            logical_id: row.logical_id.clone(),
            turn_id: "turn_orphan".to_owned(),
            status: TurnStatus::InProgress,
            created_at: 1,
            started_at: Some(1),
            completed_at: None,
            error: None,
            usage: None,
            subagent_id: None,
        })
        .await
        .expect("open turn");
    append_pending_approval(store.as_ref(), &row.logical_id).await;

    assert_eq!(
        settle_orphan_approvals(store.as_ref(), &row.logical_id)
            .await
            .expect("settle"),
        1
    );
    let settlements = settled_reason(store.as_ref(), &row.logical_id).await;
    assert_eq!(settlements[0]["reason"], "actor_lost");
}

#[test]
fn session_status_projects_waiting_as_in_progress_with_requires_action_priority() {
    let row = crate::store::SwarmSessionRow {
        logical_id: "agent-waiting".to_owned(),
        root_session_id: "0192f0c5-0000-7000-8000-0000000000aa".to_owned(),
        actor_key: "agent/agent-waiting".to_owned(),
        cwd: "/tmp".to_owned(),
        state: SessionState::Idle,
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
        agent_id: "root".to_owned(),
        agent: crate::domain::SessionAgentAttributes::default(),
        environment: crate::domain::EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    };
    let waiting = project_session(&row, None, true, None, Vec::new(), Vec::new());
    assert_eq!(waiting.status, crate::domain::SessionStatus::InProgress);
    assert_eq!(waiting.state, SessionState::Idle);
    assert!(
        waiting.turn.request_id.is_none() && waiting.turn.started_at.is_none(),
        "waiting has no live Attempt slot"
    );
    assert!(waiting.required_actions.is_empty());

    let action = serde_json::json!({
        "type": "mcp_approval_request",
        "id": "appr_1",
        "server_label": "server-a",
        "name": "search",
        "arguments": {},
    });
    let requires = project_session(&row, None, true, None, vec![action], Vec::new());
    assert_eq!(
        requires.status,
        crate::domain::SessionStatus::RequiresAction,
        "requires_action wins over waiting"
    );
    assert_eq!(
        crate::domain::SessionStatus::project(SessionState::Failed, true, false),
        crate::domain::SessionStatus::InProgress,
        "an open waiting turn projects in_progress even when the row says failed"
    );
}

#[test]
fn turns_public_fields_whitelist_unchanged() {
    let row = crate::store::SwarmTurnRow {
        logical_id: "agent-waiting".to_owned(),
        turn_id: "turn_1".to_owned(),
        status: crate::domain::TurnStatus::Waiting,
        created_at: 100,
        started_at: Some(101),
        completed_at: None,
        error: None,
        usage: Some(serde_json::json!({ "input_tokens": 1 })),
        subagent_id: None,
    };
    let value = serde_json::to_value(row.to_official()).expect("serialize");
    let mut keys: Vec<_> = value
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "agent_id",
            "completed_at",
            "created_at",
            "error",
            "id",
            "object",
            "session_id",
            "started_at",
            "status",
            "subagent_id",
            "usage",
        ],
        "turns.* 公开字段集合必须恰好 11 个键"
    );
    assert_eq!(value["status"], "waiting");
    assert_eq!(value.as_object().unwrap().len(), 11);
}
