//! 进程内宿主为一个预留根会话安装的可信 workspace，绝不从 ACP 请求构造。

use std::io;

use super::AcpServerConfig;

/// 部署面注入的可信 workspace 连接器。
///
/// 具体实现与传输细节属 middlewares 公开装配面；本装配点只转存并在宿主
/// 建池时交回，不在此解释其内容。
pub type VaultWorkspaceConnector = peri_middlewares::mcp::VaultWorkspaceConnector;

#[derive(Clone)]
pub(crate) struct VaultWorkspaceBinding {
    pub root_id: String,
    pub connector: VaultWorkspaceConnector,
}

impl AcpServerConfig {
    pub fn bind_vault_workspace(
        &mut self,
        root_id: String,
        connector: VaultWorkspaceConnector,
    ) -> io::Result<()> {
        if !self.reserved_root_session_id
            || self.workspace_assembly.is_none()
            || root_id.is_empty()
            || self.vault_workspace.is_some()
        {
            return Err(io::Error::other("invalid Vault workspace host binding"));
        }
        self.lazy_workspace = false;
        self.vault_workspace = Some(VaultWorkspaceBinding { root_id, connector });
        Ok(())
    }
}
