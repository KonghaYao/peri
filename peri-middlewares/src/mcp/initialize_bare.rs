//! Bare sessions admit only the workspace selected by the host.

use std::path::Path;
use std::sync::Arc;

use super::{publish_config_failure, ConfigSource, McpClientPool, McpInitStatus};
use crate::mcp::config;

impl McpClientPool {
    /// Initialize only builtin workspace tools, without loading user integrations.
    /// Uses the normal discovery, readiness and owned shutdown lifecycle.
    pub async fn run_initialize_bare(
        pool: Arc<Self>,
        cwd: &Path,
        status_tx: tokio::sync::watch::Sender<McpInitStatus>,
    ) {
        pool.seal_builtin_context();
        let loaded = match pool.configuration_snapshot.get() {
            Some(snapshot) => config::load_bare_config_from_snapshot_with_mode(
                snapshot,
                pool.frozen_builtin_mode.get().copied(),
            ),
            None => config::load_bare_config_with_mode(pool.frozen_builtin_mode.get().copied()),
        };
        let mut config = match loaded {
            Ok(config) => config,
            Err(error) => {
                publish_config_failure(&pool, &status_tx, &error.to_string());
                return;
            }
        };
        if !pool
            .builtin_available
            .load(std::sync::atomic::Ordering::Acquire)
        {
            config
                .mcp_servers
                .retain(|_, server| !matches!(server.source, Some(ConfigSource::Builtin { .. })));
        }
        // Bare keeps only Workspace, but an explicit session Workspace must still
        // replace the builtin before discovery and readiness are published.
        if let Some(workspace) = pool
            .session_servers
            .get()
            .and_then(|servers| servers.get("workspace"))
        {
            config
                .mcp_servers
                .insert("workspace".to_owned(), workspace.clone());
        }
        Self::initialize_config(pool, cwd, config, Default::default(), status_tx, None).await;
    }
}
