//! Reserved caller MCP server labels at the actor create/environment boundary.
//!
//! The HTTP parser rejects these labels first; these tests prove the service
//! path does not depend on that gate and that `none` no longer skips it through
//! its early return.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::domain::{EnvironmentKind, ErrorCode, ErrorKind, LogicalId, McpToolSpec};
use crate::service::{CreateSessionCommand, SessionCommands};
use crate::store::{MemorySwarmStore, SwarmStore};

const RESERVED_LABELS: [&str; 9] = [
    "workspace",
    "Workspace",
    "WORKSPACE",
    "peri",
    "Peri",
    "PERI",
    "swarm_artifacts",
    "Swarm_Artifacts",
    "SWARM_ARTIFACTS",
];

fn service(store: Arc<MemorySwarmStore>, store_dir: &tempfile::TempDir) -> AcpSwarmService {
    let mut config = ActorServiceConfig::cluster_closed();
    config.session_store_path = Some(store_dir.path().join("threads.db"));
    AcpSwarmService::new(store as Arc<dyn SwarmStore>, config)
}

fn command(
    logical_id: &str,
    labels: &[&str],
    environment: EnvironmentKind,
) -> CreateSessionCommand {
    CreateSessionCommand {
        logical_id: LogicalId::parse(logical_id).expect("valid logical id"),
        cwd: PathBuf::from("/tmp"),
        model: None,
        instructions: None,
        mcp_tools: labels
            .iter()
            .map(|label| McpToolSpec::new(*label, "https://mcp.example.test/mcp"))
            .collect(),
        metadata: Default::default(),
        prompt_cache_options: Default::default(),
        initial_input: None,
        initial_input_id: None,
        saved_agent: None,
        environment,
        environment_id: None,
        vault_ids: crate::vaults::session::VaultIds::Keep,
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: false,
    }
}

fn assert_reserved_error(error: &SwarmError, label: &str, field: &str, context: &str) {
    assert_eq!(error.kind(), ErrorKind::Conflict, "{context}");
    assert_eq!(error.code(), ErrorCode::IdentityConflict, "{context}");
    assert_eq!(error.details()["field"], json!(field), "{context}");
    assert_eq!(error.details()["serverLabel"], json!(label), "{context}");
    assert_eq!(
        error.details()["reason"],
        json!("reserved_server_label"),
        "{context}"
    );
    assert!(
        !error.message().contains("workspace"),
        "{context}: message must not name the internal workspace binding"
    );
}

#[tokio::test]
async fn reserved_labels_are_rejected_on_none_and_hosted_create_paths() {
    for environment in [EnvironmentKind::None, EnvironmentKind::OpenAiHosted] {
        for (index, label) in RESERVED_LABELS.iter().enumerate() {
            let store = Arc::new(MemorySwarmStore::new());
            let store_dir = tempfile::tempdir().expect("store dir");
            let service = service(Arc::clone(&store), &store_dir);
            let logical_id = format!("agent-reserved-{}-{index}", environment.as_str());
            let error = service
                .create_session(command(&logical_id, &[label], environment))
                .await
                .expect_err("reserved server label");
            assert_reserved_error(
                &error,
                label,
                "tools[0].server_label",
                &format!("{environment:?} {label}"),
            );
            assert!(
                store
                    .swarm_get_session(&logical_id)
                    .await
                    .expect("get session")
                    .is_none(),
                "{environment:?} {label} must not persist a session row"
            );
        }
    }
}

#[tokio::test]
async fn bind_environment_rejects_reserved_labels_before_the_none_early_return() {
    for environment in [EnvironmentKind::None, EnvironmentKind::OpenAiHosted] {
        let store = Arc::new(MemorySwarmStore::new());
        let store_dir = tempfile::tempdir().expect("store dir");
        let service = service(store, &store_dir);
        let command = command(
            "agent-reserved-order",
            &["alpha", "Swarm_Artifacts"],
            environment,
        );
        let error = service
            .bind_environment(&command)
            .await
            .expect_err("reserved second label");
        assert_reserved_error(
            &error,
            "Swarm_Artifacts",
            "tools[1].server_label",
            &format!("{environment:?}"),
        );
    }
}

#[tokio::test]
async fn bind_environment_keeps_a_legal_near_reserved_label_addressable() {
    let store = Arc::new(MemorySwarmStore::new());
    let store_dir = tempfile::tempdir().expect("store dir");
    let service = service(store, &store_dir);
    let command = command(
        "agent-legal-near-reserved",
        &[
            "workspace-companion",
            "peri-tools",
            "swarm_artifacts_backup",
        ],
        EnvironmentKind::None,
    );
    let (environment, binding) = service
        .bind_environment(&command)
        .await
        .expect("legal labels pass");
    assert_eq!(environment.kind, EnvironmentKind::None);
    assert!(binding.is_none());
}
