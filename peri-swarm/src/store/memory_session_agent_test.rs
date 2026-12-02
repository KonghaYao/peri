use super::*;

fn saved_row() -> SwarmSessionRow {
    let mut row = session_row("agent-saved", "/tmp");
    row.agent_id = "agent_saved".to_owned();
    row.agent.name = Some("Saved".to_owned());
    row.agent.reasoning.effort = Some(crate::domain::ReasoningEffort::High);
    row.agent.service_tier = crate::domain::ServiceTier::Flex;
    row
}

#[tokio::test]
async fn session_agent_identity_and_snapshot_are_frozen_by_upsert() {
    let store = MemorySwarmStore::new();
    let row = saved_row();
    store
        .swarm_upsert_session(row.clone())
        .await
        .expect("insert snapshot");
    store
        .swarm_upsert_session(row.clone())
        .await
        .expect("identical retry is idempotent");

    for mutate in [
        (|row: &mut SwarmSessionRow| row.agent_id = "agent_other".to_owned())
            as fn(&mut SwarmSessionRow),
        |row: &mut SwarmSessionRow| row.agent.name = Some("Renamed".to_owned()),
        |row: &mut SwarmSessionRow| row.agent.reasoning.effort = None,
        |row: &mut SwarmSessionRow| row.model = Some("model-other".to_owned()),
        |row: &mut SwarmSessionRow| row.instructions = Some("different".to_owned()),
        |row: &mut SwarmSessionRow| {
            row.mcp_tools = vec![McpToolSpec::new("other", "https://mcp.example.test/v1")]
        },
    ] {
        let mut changed = row.clone();
        mutate(&mut changed);
        let error = store
            .swarm_upsert_session(changed)
            .await
            .expect_err("a frozen snapshot cannot be replaced by an upsert");
        assert!(matches!(error, StoreError::Conflict(_)), "{error:?}");
        assert_eq!(
            store
                .swarm_get_session("agent-saved")
                .await
                .expect("read")
                .expect("row"),
            row,
            "the original row survives a rejected retry"
        );
    }
}

#[tokio::test]
async fn patch_model_and_mcp_change_only_effective_agent_fields() {
    let store = MemorySwarmStore::new();
    let row = saved_row();
    store
        .swarm_upsert_session(row.clone())
        .await
        .expect("insert snapshot");
    let replacement = vec![McpToolSpec::new("other", "https://mcp.example.test/v2")];
    store
        .swarm_patch_session(SwarmSessionPatch {
            logical_id: "agent-saved".to_owned(),
            model: Some("model-next".to_owned()),
            mcp_tools: Some(replacement.clone()),
            metadata: None,
            prompt_cache_options: None,
            last_activity_at: None,
        })
        .await
        .expect("patch");
    let patched = store
        .swarm_get_session("agent-saved")
        .await
        .expect("read")
        .expect("row");
    assert_eq!(patched.model.as_deref(), Some("model-next"));
    assert_eq!(patched.mcp_tools, replacement);
    assert_eq!(patched.agent_id, row.agent_id);
    assert_eq!(patched.agent, row.agent);
    assert_eq!(patched.instructions, row.instructions);
    let resource = patched.agent_resource();
    assert_eq!(resource.id, "agent_saved");
    assert_eq!(resource.name.as_deref(), Some("Saved"));
    assert_eq!(resource.model, "model-next");
    assert_eq!(resource.tools.len(), 1);
    assert_eq!(resource.tools[0].server_label, "other");
}
