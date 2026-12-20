//! Gating and redaction tests for the internal `swarm_artifacts` MCP binding.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::{AcpSwarmService, ActorServiceConfig};
use crate::artifacts::{
    ArtifactBlobStore, ArtifactMcpKey, ArtifactOptions, ArtifactService, BlobError, BlobRange,
    BlobStat, BlobStream,
};
use crate::domain::LogicalId;
use crate::store::{MemorySwarmStore, SwarmStore};

/// The binding gate never touches blob storage; this stub only satisfies
/// [`ArtifactService::new`].
struct UnusedBlobs;

#[async_trait]
impl ArtifactBlobStore for UnusedBlobs {
    async fn stat(&self, _key: &str) -> Result<BlobStat, BlobError> {
        Err(BlobError::NotFound)
    }

    async fn write_file(&self, _key: &str, _path: &std::path::Path) -> Result<(), BlobError> {
        Err(BlobError::Unavailable("unused in actor tests".to_owned()))
    }

    async fn open(&self, _key: &str, _range: Option<BlobRange>) -> Result<BlobStream, BlobError> {
        Err(BlobError::NotFound)
    }

    async fn delete(&self, _key: &str) -> Result<(), BlobError> {
        Ok(())
    }
}

fn logical_id() -> LogicalId {
    LogicalId::parse("agent-artifacts").expect("logical id")
}

fn artifact_service() -> Arc<ArtifactService> {
    Arc::new(ArtifactService::new(
        Arc::new(MemorySwarmStore::new()) as Arc<dyn SwarmStore>,
        Arc::new(UnusedBlobs),
        ArtifactOptions {
            staging_dir: PathBuf::from("unused-artifact-staging"),
            max_file_bytes: 1024,
            read_concurrency: 1,
            io_timeout: Duration::from_secs(1),
        },
    ))
}

fn service(config: ActorServiceConfig) -> AcpSwarmService {
    AcpSwarmService::new(
        Arc::new(MemorySwarmStore::new()) as Arc<dyn SwarmStore>,
        config,
    )
}

fn signing_key() -> ArtifactMcpKey {
    ArtifactMcpKey::derive_from_secret(b"actor-test-secret")
}

#[test]
fn artifacts_mcp_is_skipped_without_an_artifact_service() {
    let config = ActorServiceConfig {
        internal_base_url: Some("http://127.0.0.1:44001/".to_owned()),
        artifact_mcp_key: Some(signing_key()),
        ..ActorServiceConfig::cluster_closed()
    };
    assert!(service(config)
        .artifacts_mcp(&logical_id(), "root-a")
        .is_none());
}

#[test]
fn artifacts_mcp_is_skipped_without_an_internal_base_url() {
    let config = ActorServiceConfig {
        artifacts: Some(artifact_service()),
        artifact_mcp_key: Some(signing_key()),
        ..ActorServiceConfig::cluster_closed()
    };
    assert!(service(config)
        .artifacts_mcp(&logical_id(), "root-a")
        .is_none());
}

#[test]
fn artifacts_mcp_is_skipped_without_the_signing_key() {
    let config = ActorServiceConfig {
        artifacts: Some(artifact_service()),
        internal_base_url: Some("http://127.0.0.1:44001".to_owned()),
        ..ActorServiceConfig::cluster_closed()
    };
    assert!(service(config)
        .artifacts_mcp(&logical_id(), "root-a")
        .is_none());
}

#[test]
fn artifacts_mcp_binds_the_internal_route_with_a_verifiable_session_token() {
    let key = signing_key();
    let config = ActorServiceConfig {
        artifacts: Some(artifact_service()),
        internal_base_url: Some("http://127.0.0.1:44001/".to_owned()),
        artifact_mcp_key: Some(key.clone()),
        ..ActorServiceConfig::cluster_closed()
    };
    let binding = service(config)
        .artifacts_mcp(&logical_id(), "root-a")
        .expect("all three injection inputs are configured");
    assert_eq!(
        binding.url,
        "http://127.0.0.1:44001/v1/internal/artifacts/mcp"
    );
    let claims = key.verify(binding.token.as_str()).expect("fresh token");
    assert_eq!(claims.logical_id, logical_id());
    assert_eq!(claims.root_session_id, "root-a");
}

#[test]
fn configuration_debug_redacts_the_artifact_mcp_key_and_base_url() {
    let key = ArtifactMcpKey::derive_from_secret(b"artifact-secret-marker");
    let config = ActorServiceConfig {
        artifacts: Some(artifact_service()),
        internal_base_url: Some("http://127.0.0.1:44999".to_owned()),
        artifact_mcp_key: Some(key),
        ..ActorServiceConfig::cluster_closed()
    };
    let debug = format!("{config:?}");
    assert!(!debug.contains("artifact-secret-marker"));
    assert!(!debug.contains("44999"));
    assert!(debug.contains("artifacts_configured: true"));
    assert!(debug.contains("internal_base_url_configured: true"));
    assert!(debug.contains("artifact_mcp_key: Some(\"<redacted>\")"));
}

#[test]
fn legacy_artifact_labels_are_excluded_before_approval_and_acp_setup() {
    use crate::domain::McpToolSpec;
    let mut tools: Vec<_> = [
        "first",
        "swarm_artifacts",
        "Swarm_Artifacts",
        "swarm_artifacts_backup",
    ]
    .into_iter()
    .map(|name| McpToolSpec::new(name, "https://example.test/mcp"))
    .collect();
    AcpSwarmService::filter_legacy_artifacts(&logical_id(), &mut tools);
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.server_label.as_str())
            .collect::<Vec<_>>(),
        ["first", "swarm_artifacts_backup"]
    );
}
