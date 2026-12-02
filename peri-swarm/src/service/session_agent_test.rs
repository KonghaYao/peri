use super::{compare_attach, resolve_attach, resolve_create, SessionAgentFields};
use crate::domain::{
    AgentDefinition, AgentReasoning, AgentRow, Compaction, ErrorCode, ErrorKind, Experimental,
    McpAgentTool, McpConnectionOrigin, McpHeader, McpToolSpec, McpTransport, MultiAgent,
    PersistedAgentTool, ReasoningEffort, SavedAgentSelection, ServiceTier, SessionAgentAttributes,
    SessionAgentOverrides, UpdateField, SESSION_AGENT_ROOT_ID,
};
use crate::store::MemorySwarmStore;
use crate::store::{AgentStore, SwarmSessionRow};

fn saved_definition(model: &str) -> AgentDefinition {
    AgentDefinition {
        model: model.to_owned(),
        instructions: Some("saved instructions".to_owned()),
        name: Some("saved name".to_owned()),
        metadata: Default::default(),
        tools: vec![PersistedAgentTool::Mcp(McpAgentTool {
            allowed_tools: Some(vec!["read".to_owned()]),
            connection_origin: McpConnectionOrigin::Service,
            credential_id: None,
            request_metadata: Default::default(),
            required: false,
            server_label: "saved-server".to_owned(),
            transport: McpTransport::Http {
                headers: Default::default(),
                server_url: "https://saved.example.test/mcp".to_owned(),
            },
        })],
        multi_agent: MultiAgent::disabled(),
        reasoning: AgentReasoning::default(),
        service_tier: ServiceTier::Auto,
        text: Default::default(),
        compaction: Compaction::default(),
        experimental: Experimental::default(),
    }
}

async fn store_with(definition: AgentDefinition) -> MemorySwarmStore {
    let store = MemorySwarmStore::new();
    store
        .create_agent(AgentRow {
            id: "agent_saved".to_owned(),
            created_at: 1,
            updated_at: 1,
            definition,
        })
        .await
        .expect("saved agent");
    store
}

fn legacy() -> SessionAgentFields {
    SessionAgentFields {
        model: None,
        instructions: None,
        mcp_tools: Vec::new(),
    }
}

fn selection(overrides: SessionAgentOverrides) -> SavedAgentSelection {
    SavedAgentSelection::http("agent_saved", overrides)
}

#[tokio::test]
async fn saved_agent_create_freezes_its_identity_and_executable_fields() {
    let store = store_with(saved_definition("saved-model")).await;
    let resolved = resolve_create(
        &store,
        Some(&selection(SessionAgentOverrides::default())),
        legacy(),
    )
    .await
    .expect("resolved");

    assert_eq!(resolved.agent_id, "agent_saved");
    assert_eq!(resolved.attributes.name.as_deref(), Some("saved name"));
    assert_eq!(resolved.attributes.reasoning, AgentReasoning::default());
    assert_eq!(resolved.model.as_deref(), Some("saved-model"));
    assert_eq!(resolved.instructions.as_deref(), Some("saved instructions"));
    assert_eq!(resolved.mcp_tools.len(), 1);
    let tool = &resolved.mcp_tools[0];
    assert_eq!(tool.server_label, "saved-server");
    assert_eq!(tool.server_url, "https://saved.example.test/mcp");
    assert_eq!(tool.allowed_tools, Some(serde_json::json!(["read"])));
    assert!(tool.headers.is_empty());
}

#[tokio::test]
async fn saved_agent_create_keeps_inline_tool_declarations_verbatim() {
    let store = store_with(saved_definition("saved-model")).await;
    // The filter object and the Peri `require_approval`/`defer_loading`
    // extensions have no `PersistedAgentTool` slot; a round trip through the
    // registry view would silently drop them (and `require_approval` is an
    // approval fail-open).
    for allowed_tools in [
        serde_json::json!({"mode": "filter", "tool_names": ["read"]}),
        serde_json::json!(["read", "write"]),
    ] {
        let mut extra = serde_json::Map::new();
        extra.insert("defer_loading".to_owned(), serde_json::json!(false));
        let tool = McpToolSpec {
            require_approval: Some(serde_json::json!("always")),
            allowed_tools: Some(allowed_tools.clone()),
            extra,
            ..McpToolSpec::new("inline-server", "https://inline.example.test/mcp")
        };
        let overrides = SessionAgentOverrides {
            tools: UpdateField::Set(vec![tool.clone()]),
            ..SessionAgentOverrides::default()
        };
        let resolved = resolve_create(&store, Some(&selection(overrides)), legacy())
            .await
            .expect("resolved");
        assert_eq!(resolved.mcp_tools, vec![tool.clone()], "{allowed_tools}");
        let kept = &resolved.mcp_tools[0];
        assert_eq!(kept.allowed_tools, Some(allowed_tools));
        assert_eq!(kept.require_approval, Some(serde_json::json!("always")));
        assert_eq!(
            kept.extra.get("defer_loading"),
            Some(&serde_json::json!(false))
        );
    }
}

#[tokio::test]
async fn saved_agent_create_still_clears_inline_tools_through_the_typed_view() {
    let store = store_with(saved_definition("saved-model")).await;
    let overrides = SessionAgentOverrides {
        tools: UpdateField::Clear,
        ..SessionAgentOverrides::default()
    };
    let resolved = resolve_create(&store, Some(&selection(overrides)), legacy())
        .await
        .expect("cleared tools");
    assert!(resolved.mcp_tools.is_empty());
}

#[tokio::test]
async fn overrides_are_merged_before_applicability() {
    // The saved definition is not executable on its own.
    let mut definition = saved_definition("saved-model");
    definition.reasoning = AgentReasoning {
        effort: Some(ReasoningEffort::High),
        summary: None,
    };
    let store = store_with(definition).await;

    let error = resolve_create(
        &store,
        Some(&selection(SessionAgentOverrides::default())),
        legacy(),
    )
    .await
    .expect_err("saved reasoning is unsupported");
    assert_eq!(error.code(), ErrorCode::UnsupportedContract);
    assert_eq!(error.details()["param"], "agent.reasoning");

    let overrides = SessionAgentOverrides {
        reasoning: UpdateField::Clear,
        ..SessionAgentOverrides::default()
    };
    let resolved = resolve_create(&store, Some(&selection(overrides)), legacy())
        .await
        .expect("clearing the saved policy makes the session executable");
    assert_eq!(resolved.attributes.reasoning, AgentReasoning::default());
}

#[tokio::test]
async fn each_nondefault_option_is_rejected_with_its_agent_path() {
    type Mutate = fn(&mut AgentDefinition);
    let cases: Vec<(&str, Mutate)> = vec![
        ("agent.multi_agent.enabled", |definition| {
            definition.multi_agent = MultiAgent {
                enabled: true,
                max_concurrent_subagents: None,
            };
        }),
        ("agent.reasoning", |definition| {
            definition.reasoning = AgentReasoning {
                effort: Some(ReasoningEffort::Low),
                summary: None,
            };
        }),
        ("agent.service_tier", |definition| {
            definition.service_tier = ServiceTier::Default;
        }),
        ("agent.compaction.async", |definition| {
            definition.compaction = Compaction { asynchronous: true };
        }),
        ("agent.experimental.time_awareness", |definition| {
            definition.experimental.time_awareness = true;
        }),
    ];
    for (param, mutate) in cases {
        let mut definition = saved_definition("saved-model");
        mutate(&mut definition);
        let store = store_with(definition).await;
        let error = resolve_create(
            &store,
            Some(&selection(SessionAgentOverrides::default())),
            legacy(),
        )
        .await
        .expect_err(param);
        assert_eq!(error.kind(), ErrorKind::Unprocessable, "{param}");
        assert_eq!(error.details()["param"], param, "{param}");
    }
}

#[tokio::test]
async fn unknown_saved_agent_is_a_404_on_the_agent_field() {
    let store = MemorySwarmStore::new();
    let error = resolve_create(
        &store,
        Some(&SavedAgentSelection::http(
            "agent_missing",
            SessionAgentOverrides::default(),
        )),
        legacy(),
    )
    .await
    .expect_err("unknown saved agent");
    assert_eq!(error.kind(), ErrorKind::NotFound);
    assert_eq!(error.code(), ErrorCode::UnknownAgent);
    assert_eq!(error.details()["field"], "agent_id");
    assert_eq!(error.details()["received"], "agent_missing");
}

#[tokio::test]
async fn automation_selection_uses_the_automation_diagnostic_path() {
    let mut definition = saved_definition("saved-model");
    definition.experimental.time_awareness = true;
    let store = store_with(definition).await;
    let error = resolve_create(
        &store,
        Some(&SavedAgentSelection::automation("agent_saved")),
        legacy(),
    )
    .await
    .expect_err("unsupported");
    assert_eq!(
        error.details()["param"],
        "target.agent.experimental.time_awareness"
    );
}

fn root_row() -> SwarmSessionRow {
    row(
        SESSION_AGENT_ROOT_ID,
        None,
        None,
        Vec::new(),
        Default::default(),
    )
}

fn saved_row() -> SwarmSessionRow {
    row(
        "agent_saved",
        Some("saved-model".to_owned()),
        Some("saved instructions".to_owned()),
        vec![McpToolSpec::new(
            "saved-server",
            "https://saved.example.test/mcp",
        )],
        SessionAgentAttributes {
            name: Some("saved name".to_owned()),
            ..SessionAgentAttributes::default()
        },
    )
}

fn row(
    agent_id: &str,
    model: Option<String>,
    instructions: Option<String>,
    mcp_tools: Vec<McpToolSpec>,
    agent: SessionAgentAttributes,
) -> SwarmSessionRow {
    SwarmSessionRow {
        logical_id: "agent-01".to_owned(),
        root_session_id: "root-1".to_owned(),
        actor_key: "agent/agent-01".to_owned(),
        cwd: "/tmp".to_owned(),
        state: crate::domain::SessionState::Idle,
        model,
        instructions,
        mcp_tools,
        agent_id: agent_id.to_owned(),
        agent,
        environment: crate::domain::EnvironmentRef::none(),
        metadata: Default::default(),
        prompt_cache_options: None,
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        last_activity_at: "2026-01-01T00:00:00Z".to_owned(),
        last_item_seq: 0,
    }
}

#[test]
fn attach_rejects_rebinding_in_both_directions() {
    let saved = saved_row();
    let error = resolve_attach(&saved, None, legacy()).expect_err("saved row needs its id");
    assert_eq!(error.code(), ErrorCode::IdentityConflict);
    assert_eq!(error.details()["field"], "agent_id");

    let root = root_row();
    let error = resolve_attach(
        &root,
        Some(&selection(SessionAgentOverrides::default())),
        legacy(),
    )
    .expect_err("root row cannot become saved");
    assert_eq!(error.code(), ErrorCode::IdentityConflict);
    assert_eq!(error.details()["field"], "agent_id");

    let error = resolve_attach(
        &saved,
        Some(&SavedAgentSelection::http(
            "agent_other",
            SessionAgentOverrides::default(),
        )),
        legacy(),
    )
    .expect_err("saved row cannot be rebound");
    assert_eq!(error.details()["field"], "agent_id");
}

#[test]
fn attach_never_treats_the_root_selector_as_a_saved_agent() {
    let root = root_row();
    let error = resolve_attach(
        &root,
        Some(&SavedAgentSelection::http(
            SESSION_AGENT_ROOT_ID,
            SessionAgentOverrides::default(),
        )),
        legacy(),
    )
    .expect_err("`agent_id: root` never selects the saved registry");
    assert_eq!(error.kind(), ErrorKind::NotFound);
    assert_eq!(error.code(), ErrorCode::UnknownAgent);
    assert_eq!(error.details()["received"], SESSION_AGENT_ROOT_ID);
}

#[test]
fn attach_accepts_explicit_overrides_equal_to_the_snapshot() {
    let saved = saved_row();
    let effective = resolve_attach(
        &saved,
        Some(&selection(SessionAgentOverrides {
            model: UpdateField::Set("saved-model".to_owned()),
            instructions: UpdateField::Set("saved instructions".to_owned()),
            tools: UpdateField::Set(saved.mcp_tools.clone()),
            ..SessionAgentOverrides::default()
        })),
        legacy(),
    )
    .expect("equal values are syntactically valid");
    compare_attach(&saved, &effective, Some("saved-model".to_owned()))
        .expect("an explicit value equal to the snapshot is not a conflict");
}

#[test]
fn attach_uses_the_stored_snapshot_and_compares_explicit_overrides() {
    let saved = saved_row();
    let effective = resolve_attach(
        &saved,
        Some(&selection(SessionAgentOverrides::default())),
        legacy(),
    )
    .expect("same id attaches");
    assert_eq!(effective.model.as_deref(), Some("saved-model"));
    assert_eq!(
        effective.instructions.as_deref(),
        Some("saved instructions")
    );
    assert_eq!(effective.mcp_tools, saved.mcp_tools);
    compare_attach(&saved, &effective, Some("saved-model".to_owned()))
        .expect("no change is not a conflict");

    let different = resolve_attach(
        &saved,
        Some(&selection(SessionAgentOverrides {
            instructions: UpdateField::Set("new instructions".to_owned()),
            ..SessionAgentOverrides::default()
        })),
        legacy(),
    )
    .expect("syntax is valid");
    let error = compare_attach(&saved, &different, Some("saved-model".to_owned()))
        .expect_err("instructions are frozen");
    assert_eq!(error.code(), ErrorCode::IdentityConflict);
    assert_eq!(error.details()["field"], "agent.instructions");

    let cleared = resolve_attach(
        &saved,
        Some(&selection(SessionAgentOverrides {
            tools: UpdateField::Clear,
            ..SessionAgentOverrides::default()
        })),
        legacy(),
    )
    .expect("syntax is valid");
    let error = compare_attach(&saved, &cleared, Some("saved-model".to_owned()))
        .expect_err("tools are frozen");
    assert_eq!(error.details()["field"], "agent.tools");
}

#[test]
fn attach_validates_overrides_before_comparing_them() {
    let saved = saved_row();
    let error = resolve_attach(
        &saved,
        Some(&selection(SessionAgentOverrides {
            service_tier: UpdateField::Set(ServiceTier::Default),
            ..SessionAgentOverrides::default()
        })),
        legacy(),
    )
    .expect_err("unsupported policy is a 422 before any conflict");
    assert_eq!(error.kind(), ErrorKind::Unprocessable);
    assert_eq!(error.details()["param"], "agent.service_tier");
}

#[test]
fn root_attach_keeps_the_existing_instruction_and_tool_rules() {
    let root = root_row();
    let effective = resolve_attach(
        &root,
        None,
        SessionAgentFields {
            model: None,
            instructions: Some("other".to_owned()),
            mcp_tools: Vec::new(),
        },
    )
    .expect("root identity");
    let error = compare_attach(&root, &effective, None).expect_err("instructions differ");
    assert_eq!(error.details()["field"], "instructions");
}

#[test]
fn stored_tool_headers_are_not_part_of_the_public_snapshot() {
    let tool = McpToolSpec {
        headers: vec![McpHeader {
            name: "Authorization".to_owned(),
            value: "Bearer secret".to_owned(),
        }],
        ..McpToolSpec::new(
            "saved-server",
            "https://user:pass@saved.example.test/mcp?q=1",
        )
    };
    let resource = crate::domain::SessionAgentResource::from_snapshot(
        "agent_saved",
        &SessionAgentAttributes {
            name: Some("saved name".to_owned()),
            ..SessionAgentAttributes::default()
        },
        Some("saved-model".to_owned()),
        &[tool],
        Some("saved instructions".to_owned()),
    );
    let json = serde_json::to_value(resource).expect("serialized");
    let public = &json["tools"][0];
    assert_eq!(
        public["transport"]["server_url"],
        "https://saved.example.test/mcp"
    );
    assert!(public.get("headers").is_none());
    assert_eq!(public["credential_id"], serde_json::Value::Null);
    assert_eq!(public["request_metadata"], serde_json::json!({}));
    assert_eq!(public["required"], false);
    assert_eq!(public["connection_origin"], "service");
}

#[tokio::test]
async fn registry_failures_are_503_not_404() {
    let store = store_with(saved_definition("saved-model")).await;
    store.fail_agent_reads();
    let error = resolve_create(
        &store,
        Some(&selection(SessionAgentOverrides::default())),
        legacy(),
    )
    .await
    .expect_err("unavailable registry");
    assert_eq!(error.kind(), ErrorKind::Unavailable);
    assert_eq!(error.code(), ErrorCode::RegistryUnavailable);
    assert_eq!(error.details()["operation"], "get_agent");

    let store = MemorySwarmStore::new();
    store.detach_agents_port();
    let error = resolve_create(
        &store,
        Some(&selection(SessionAgentOverrides::default())),
        legacy(),
    )
    .await
    .expect_err("agents port missing");
    assert_eq!(error.code(), ErrorCode::RegistryUnavailable);
    assert_eq!(error.details()["operation"], "agents");
}
