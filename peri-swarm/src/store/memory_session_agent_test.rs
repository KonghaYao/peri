use super::*;
use crate::store::VaultStore;
use crate::vaults::model::{Mount, MountIdentity};
use crate::vaults::snapshot::{MountWrite, NetworkPlan};
use crate::vaults::VaultError;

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

fn window(
    agent_id: Option<&str>,
    metadata: &[(&str, &str)],
    after: Option<&str>,
) -> SessionsWindow {
    SessionsWindow {
        order: ItemOrder::Asc,
        after: after.map(str::to_owned),
        limit: 10,
        agent_id: agent_id.map(str::to_owned),
        metadata: metadata
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
    }
}

#[tokio::test]
async fn session_agent_filter_is_an_exact_snapshot_equality() {
    let store = MemorySwarmStore::new();
    let mut root = session_row("agent-root", "/tmp");
    root.metadata.insert("team".to_owned(), "a".to_owned());
    let mut saved = saved_row();
    saved.metadata.insert("team".to_owned(), "b".to_owned());
    let mut other = session_row("agent-other", "/tmp");
    other.agent_id = "agent_other".to_owned();
    for row in [root, saved, other] {
        store.swarm_upsert_session(row).await.expect("insert");
    }

    let ids = |rows: Vec<SwarmSessionRow>| {
        rows.into_iter()
            .map(|row| row.logical_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(store
            .swarm_list_sessions(&window(None, &[], None))
            .await
            .expect("all")),
        vec!["agent-other", "agent-root", "agent-saved"]
    );
    assert_eq!(
        ids(store
            .swarm_list_sessions(&window(Some("root"), &[], None))
            .await
            .expect("root")),
        vec!["agent-root"]
    );
    assert_eq!(
        ids(store
            .swarm_list_sessions(&window(Some("agent_saved"), &[], None))
            .await
            .expect("saved")),
        vec!["agent-saved"]
    );
    assert!(store
        .swarm_list_sessions(&window(Some("agent_deleted"), &[], None))
        .await
        .expect("unknown id")
        .is_empty());
    assert!(store
        .swarm_list_sessions(&window(Some(""), &[], None))
        .await
        .expect("empty id")
        .is_empty());
    // No prefix or case folding.
    assert!(store
        .swarm_list_sessions(&window(Some("agent_sav"), &[], None))
        .await
        .expect("prefix")
        .is_empty());
    assert!(store
        .swarm_list_sessions(&window(Some("AGENT_SAVED"), &[], None))
        .await
        .expect("case")
        .is_empty());

    // Metadata ANDs with the identity filter in the same page.
    assert_eq!(
        ids(store
            .swarm_list_sessions(&window(Some("root"), &[("team", "a")], None))
            .await
            .expect("metadata match")),
        vec!["agent-root"]
    );
    assert!(store
        .swarm_list_sessions(&window(Some("root"), &[("team", "b")], None))
        .await
        .expect("metadata mismatch")
        .is_empty());

    // The cursor applies after the identity filter, never before pagination.
    assert!(store
        .swarm_list_sessions(&window(Some("agent_saved"), &[], Some("agent-saved")))
        .await
        .expect("cursor past the only match")
        .is_empty());
}

#[tokio::test]
async fn deleting_the_saved_agent_does_not_change_its_sessions() {
    use crate::domain::{AgentDefinition, AgentRow};
    use crate::store::AgentStore;
    let store = MemorySwarmStore::new();
    store
        .create_agent(AgentRow {
            id: "agent_saved".to_owned(),
            created_at: 1,
            updated_at: 1,
            definition: AgentDefinition::new("saved-model"),
        })
        .await
        .expect("agent");
    let row = saved_row();
    store
        .swarm_upsert_session(row.clone())
        .await
        .expect("session");
    store.delete_agent("agent_saved").await.expect("delete");

    let listed = store
        .swarm_list_sessions(&window(Some("agent_saved"), &[], None))
        .await
        .expect("list");
    assert_eq!(listed.len(), 1);
    let resource = listed[0].agent_resource();
    assert_eq!(resource.id, "agent_saved");
    assert_eq!(resource.model.as_str(), row.model.as_deref().unwrap_or(""));
}

#[tokio::test]
async fn root_sessions_reject_a_named_agent_before_writing() {
    let store = MemorySwarmStore::new();

    let mut upsert = session_row("agent-root-named", "/tmp");
    upsert.agent.name = Some("Named".to_owned());
    let error = store
        .swarm_upsert_session(upsert)
        .await
        .expect_err("the v4 CHECK rejects a named root session");
    assert!(matches!(error, StoreError::Unavailable(_)), "{error:?}");
    assert!(
        store
            .swarm_get_session("agent-root-named")
            .await
            .expect("read")
            .is_none(),
        "a rejected upsert writes no row"
    );

    let mut hosted = session_row("agent-hosted-named", "/tmp");
    hosted.root_session_id = "0192f0c4-0000-7000-8000-000000000002".to_owned();
    hosted.agent.name = Some("Named".to_owned());
    let binding = binding_for("agent-hosted-named");
    let error = store
        .swarm_create_hosted_session(hosted, binding, false)
        .await
        .expect_err("the v4 CHECK rejects a named root session");
    assert!(matches!(error, StoreError::Unavailable(_)), "{error:?}");
    assert!(
        store
            .swarm_get_session("agent-hosted-named")
            .await
            .expect("read")
            .is_none(),
        "a rejected hosted create writes no session row"
    );
    assert!(
        store
            .swarm_get_binding("env-agent-hosted-named")
            .await
            .expect("read")
            .is_none(),
        "a rejected hosted create writes no binding row"
    );
}

fn mounted_row(agent_id: &str, name: Option<&str>) -> SwarmSessionRow {
    let mut row = session_row("agent-mounted", "/workspace");
    row.root_session_id = "root-mounted".to_owned();
    row.state = SessionState::VaultCreating;
    row.agent_id = agent_id.to_owned();
    row.agent.name = name.map(str::to_owned);
    row.environment = EnvironmentRef {
        kind: EnvironmentKind::OpenAiHosted,
        id: Some("env_vlt_mounted".to_owned()),
    };
    row
}

/// A dedicated-mount write that passes `validate_mounted_create`, so only the
/// session-agent invariant can reject it.
fn mounted_write(row: &SwarmSessionRow) -> (SwarmBindingRow, MountWrite) {
    let identity = MountIdentity {
        root_session_id: row.root_session_id.clone(),
        logical_env_id: "env_vlt_mounted".to_owned(),
        sandbox_id: "sandbox-1".to_owned(),
        workspace_path: "/workspace".to_owned(),
    };
    let binding = SwarmBindingRow {
        logical_env_id: identity.logical_env_id.clone(),
        logical_id: row.logical_id.clone(),
        sandbox_id: identity.sandbox_id.clone(),
        workspace_path: identity.workspace_path.clone(),
        sandbox_root: "/workspace".to_owned(),
        settings_profile: None,
        token_file: None,
        last_run_id: None,
        last_used_at: "2026-01-01T00:00:00Z".to_owned(),
    };
    let write = MountWrite {
        mount: Mount {
            logical_id: row.logical_id.clone(),
            generation: 1,
            vault_ids: Vec::new(),
            allowed_domains: None,
        },
        identity,
        expected_generation: None,
        added_vaults: Vec::new(),
        expected_added: Vec::new(),
        retained_ids: Vec::new(),
        retained: Vec::new(),
        plan: NetworkPlan {
            endpoints: Vec::new(),
            inject_hosts: Vec::new(),
        },
        key: None,
    };
    (binding, write)
}

#[tokio::test]
async fn mounted_create_applies_the_v4_session_agent_checks_before_writing() {
    let long_ascii = "a".repeat(65);
    let long_multibyte = "会".repeat(65);
    for (agent_id, name) in [
        (crate::domain::SESSION_AGENT_ROOT_ID, Some("Named")),
        ("", None),
        (long_ascii.as_str(), None),
        (long_multibyte.as_str(), None),
    ] {
        let store = MemorySwarmStore::new();
        let row = mounted_row(agent_id, name);
        let (binding, write) = mounted_write(&row);
        let binding_id = binding.logical_env_id.clone();
        assert_eq!(
            store
                .create_mounted_session(row.clone(), binding, write)
                .await,
            Err(VaultError::SnapshotUnavailable),
            "{agent_id:?}/{name:?} must be rejected before any write"
        );
        assert!(
            store
                .swarm_get_session(&row.logical_id)
                .await
                .expect("session")
                .is_none(),
            "a rejected mounted create writes no session row"
        );
        assert!(
            store
                .get_mount(&row.logical_id)
                .await
                .expect("mount")
                .is_none(),
            "a rejected mounted create writes no mount"
        );
        assert!(
            store
                .swarm_get_binding(&binding_id)
                .await
                .expect("binding")
                .is_none(),
            "a rejected mounted create writes no binding"
        );
    }

    // Positive controls: the unchanged write commits for a valid saved id and
    // for a 64-character multibyte id (`char_length`, not bytes).
    for (agent_id, name) in [("agent_saved", Some("Saved")), (&"会".repeat(64), None)] {
        let store = MemorySwarmStore::new();
        let row = mounted_row(agent_id, name);
        let (binding, write) = mounted_write(&row);
        store
            .create_mounted_session(row.clone(), binding, write)
            .await
            .expect("valid mounted create");
        assert_eq!(
            store
                .swarm_get_session(&row.logical_id)
                .await
                .expect("session"),
            Some(row),
        );
    }
}

impl MemorySwarmStore {
    /// Test-only: make every saved-agent read fail with an unavailable store.
    pub(crate) fn fail_agent_reads(&self) {
        self.agent_read_failure
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Test-only: report the Agents port as not assembled.
    pub(crate) fn detach_agents_port(&self) {
        self.agents_port_missing
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}
