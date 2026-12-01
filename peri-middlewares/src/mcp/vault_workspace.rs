//! 只供受信宿主注入的专用 workspace 连接；没有配置文件或 ACP wire 表示。

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rmcp::service::ClientInitializeError;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::StreamableHttpClientTransport;

use super::client::{self, McpServiceWrapper};
use super::{ConfigSource, McpClientPool, McpServerConfig};

pub const VAULT_WORKSPACE_NAME: &str = "workspace";
const ORIGIN: &str = "http://peri-vault-workspace.invalid";

#[derive(Clone)]
pub struct VaultWorkspaceConnector {
    client: reqwest::Client,
    uri: Arc<str>,
    workspace_path: String,
}

impl VaultWorkspaceConnector {
    #[cfg(unix)]
    pub fn new(
        socket: PathBuf,
        authorization: &[u8],
        sandbox_id: &str,
        generation: i64,
        run_id: &str,
        workspace_path: String,
    ) -> io::Result<Self> {
        fn id(value: &str, prefix: &str, len: usize) -> bool {
            value.strip_prefix(prefix).is_some_and(|value| {
                value.len() == len
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        }
        let denied = || io::Error::other("invalid private Vault workspace connector");
        if !socket.is_absolute()
            || !id(sandbox_id, "sbx_", 32)
            || generation < 1
            || !id(run_id, "run_", 24)
            || !std::path::Path::new(&workspace_path).is_absolute()
            || !authorization
                .strip_prefix(b"Bearer ")
                .is_some_and(|value| !value.is_empty())
        {
            return Err(denied());
        }
        let mut auth =
            reqwest::header::HeaderValue::from_bytes(authorization).map_err(|_| denied())?;
        auth.set_sensitive(true);
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::AUTHORIZATION, auth);
        headers.insert(
            "x-peri-vault-runtime",
            reqwest::header::HeaderValue::from_static("1"),
        );
        let client = reqwest::Client::builder()
            .unix_socket(socket)
            .default_headers(headers)
            .http1_only()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .pool_max_idle_per_host(0)
            .connect_timeout(Duration::from_secs(2))
            .build()
            .map_err(|_| denied())?;
        Ok(Self {
            client,
            uri: format!(
                "{ORIGIN}/internal/v1/vault-workspaces/{sandbox_id}/{generation}/{run_id}/mcp"
            )
            .into(),
            workspace_path,
        })
    }

    pub fn workspace_path(&self) -> &str {
        &self.workspace_path
    }

    pub(crate) fn declaration(&self) -> McpServerConfig {
        // 只登记发现和 readiness 需要的非密配置；地址、授权、tuple 由 connector 自持。
        let mut config: McpServerConfig = serde_json::from_value(serde_json::json!({
            "url": ORIGIN,
            "system_mcp": true,
        }))
        .expect("static Vault workspace config");
        config.source = Some(ConfigSource::WorkspaceRemote);
        config.workspace_path = Some(self.workspace_path.clone());
        config
    }

    pub(crate) async fn connect(
        &self,
        pool: &Arc<McpClientPool>,
        timeout: Duration,
    ) -> Result<Result<McpServiceWrapper, ClientInitializeError>, peri_time::Elapsed> {
        let config = StreamableHttpClientTransportConfig::with_uri(self.uri.clone());
        let transport = StreamableHttpClientTransport::with_client(self.client.clone(), config);
        client::serve_client_auto_for_server(transport, pool, VAULT_WORKSPACE_NAME, timeout).await
    }
}

impl McpClientPool {
    pub async fn await_vault_workspace(
        &self,
        cancel: &peri_agent::agent::AgentCancellationToken,
    ) -> io::Result<()> {
        self.await_vault_connections(cancel)
            .await
            .map_err(|_| io::Error::other("Vault workspace MCP did not become ready"))
    }

    pub fn set_vault_workspace(&self, connector: VaultWorkspaceConnector) -> io::Result<()> {
        let context = self.builtin_context.lock();
        if context.initialize_started || !self.is_open() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Vault workspace must bind before MCP initialization",
            ));
        }
        self.vault_workspace.set(connector).map_err(|_| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Vault workspace already bound",
            )
        })
    }

    pub(super) fn vault_workspace_for(&self, server: &str) -> Option<&VaultWorkspaceConnector> {
        (server == VAULT_WORKSPACE_NAME)
            .then(|| self.vault_workspace.get())
            .flatten()
    }
}
