//! Saved-agent sessions keep the Vault gate and dedicated-mount policy.
//!
//! A saved definition is resolved before the environment/Vault admission, so a
//! reference cannot smuggle caller MCP tools past the beta gate or the
//! "dedicated mount has no application tools" rule.

use peri_swarm::domain::{
    AgentDefinition, AgentRow, ErrorCode, McpAgentTool, McpConnectionOrigin, McpTransport,
    PersistedAgentTool,
};
use peri_swarm::store::AgentStore;

use super::*;

fn saved_agent_with_tools() -> AgentDefinition {
    let mut definition = AgentDefinition::new("saved-model");
    definition.name = Some("saved".to_owned());
    definition.tools = vec![PersistedAgentTool::Mcp(McpAgentTool {
        allowed_tools: None,
        connection_origin: McpConnectionOrigin::Service,
        credential_id: None,
        request_metadata: Default::default(),
        required: false,
        server_label: "saved-mcp".to_owned(),
        transport: McpTransport::Http {
            headers: Default::default(),
            server_url: "https://mcp.example.test/mcp".to_owned(),
        },
    })];
    definition
}

async fn save_agent(fixture: &Fixture, id: &str, definition: AgentDefinition) {
    fixture
        .store
        .create_agent(AgentRow {
            id: id.to_owned(),
            created_at: 1,
            updated_at: 1,
            definition,
        })
        .await
        .expect("saved agent");
}

#[tokio::test]
async fn saved_tools_do_not_bypass_the_dedicated_mount_policy() {
    let fixture = Fixture::new();
    save_agent(&fixture, "agent_saved_tools", saved_agent_with_tools()).await;
    let vault = fixture.vault().await;

    let response = fixture
        .request(
            Method::POST,
            SESSIONS,
            Some(json!({
                "logicalId": "agent-dedicated",
                "agent_id": "agent_saved_tools",
                "environment": {"type": HOSTED},
                "vault_ids": [vault]
            })),
        )
        .await;
    let actual = response.status();
    let body = to_bytes(response.into_body(), 128 * 1024)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(actual, StatusCode::UNPROCESSABLE_ENTITY, "{value}");
    assert_eq!(
        value["error"]["code"],
        json!(ErrorCode::VaultRequiresHostedEnvironment.as_str())
    );
    assert!(fixture
        .store
        .swarm_get_session("agent-dedicated")
        .await
        .expect("store")
        .is_none());
    assert_eq!(fixture.mount_generation("agent-dedicated").await, None);

    fixture.close_hosts().await;
}

#[tokio::test]
async fn a_saved_agent_without_tools_keeps_a_clean_snapshot() {
    let fixture = Fixture::new();
    let mut definition = AgentDefinition::new("saved-model");
    definition.name = Some("saved".to_owned());
    definition.instructions = Some("saved instructions".to_owned());
    save_agent(&fixture, "agent_saved_clean", definition).await;
    let vault = fixture.vault().await;

    let created = fixture
        .post(
            SESSIONS,
            json!({
                "logicalId": "agent-clean",
                "agent_id": "agent_saved_clean",
                "environment": {"type": HOSTED},
                "vault_ids": [vault]
            }),
            StatusCode::CREATED,
        )
        .await;
    assert_eq!(created["agent"]["id"], json!("agent_saved_clean"));
    assert_eq!(created["agent"]["name"], json!("saved"));
    assert_eq!(created["agent"]["model"], json!("saved-model"));
    assert_eq!(
        created["agent"]["instructions"],
        json!("saved instructions")
    );
    assert_eq!(created["agent"]["tools"], json!([]));
    assert_eq!(created["vault_ids"], json!([vault]));

    let row = fixture
        .store
        .swarm_get_session("agent-clean")
        .await
        .expect("store")
        .expect("row");
    assert_eq!(row.agent_id, "agent_saved_clean");
    assert!(row.mcp_tools.is_empty());
    // The private bridge/mount material never reaches the public projection.
    let serialized = created.to_string();
    assert!(!serialized.contains("bridge"), "{serialized}");
    assert!(!serialized.contains("secret"), "{serialized}");
    assert!(!serialized.contains("token_file"), "{serialized}");

    fixture.close_hosts().await;
}

#[tokio::test]
async fn missing_beta_still_rejects_before_the_registry() {
    let fixture = Fixture::new();
    let vault = fixture.vault().await;
    let body = json!({
        "logicalId": "agent-no-beta",
        "agent_id": "agent_missing",
        "environment": {"type": HOSTED},
        "vault_ids": [vault]
    });
    let response = fixture
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(SESSIONS)
                .header("authorization", fixture.authorization.as_str())
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(value["error"]["code"], json!("unsupported_beta"));
    assert!(fixture
        .store
        .swarm_get_session("agent-no-beta")
        .await
        .expect("store")
        .is_none());

    fixture.close_hosts().await;
}
