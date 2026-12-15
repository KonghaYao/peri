//! Compact refresh deliberately bypasses both resource caches; local edits
//! do not send MCP list/content invalidations.
use std::{sync::Arc, time::Duration};

use peri_acp_types::{
    builtin_mcp,
    plugin::ConfigSource,
    workspace_resources::{ProjectInstructionSnapshot, INSTRUCTION_REFRESH_URI},
};
use rmcp::model::{ReadResourceRequestParams, ResourceContents};
use tokio_util::sync::CancellationToken;

use super::{mcp_client_pool::collect_with_single_recollect, ClientStatus, McpClientPool};

impl McpClientPool {
    /// 冻结期项目指令读取（W5/E15）：只认真实 builtin `workspace` 实例。
    ///
    /// 身份与关闭口径与 [`Self::read_builtin_workspace_meta`] 同源（实例绑定 +
    /// Connected + A24 关闭集）；`disableBundledSkills` 等 skill 面开关不适用于
    /// 指令面。
    ///
    /// 失败语义（X5，受限 Peri profile）：
    /// - 未装配 / 实例被关闭 / 未连接 / 非本机 builtin 实例 ⇒ `Ok((None, None))`
    ///   ：指令面不适用，**不是失败**，也不回落磁盘（X4/J5）；
    /// - 实例健康但 `resources/list` / `resources/read` 失败 ⇒ `Err`：system
    ///   已声明且被选中的投递失败，调用方按 J2 补偿 fail-closed；
    /// - 文档不存在（`resources/list` 未列 main/local）⇒ `Ok(None)`，不是错误。
    ///
    /// 返回 `(main, local)`：main 为 import 展开后的正文（provider 侧解析），
    /// local 为原文；两者都可为 `None`。
    pub async fn read_builtin_workspace_instructions(
        &self,
    ) -> Result<(Option<String>, Option<String>), String> {
        let closed = self
            .builtin_instance_context()
            .map(|context| context.closed.clone())
            .unwrap_or_default();
        if self.workspace_source_closed(&closed) {
            tracing::debug!(
                "instructions: builtin workspace is closed; instruction face stays unavailable"
            );
            return Ok((None, None));
        }
        // S9a3a：lazy 远端 workspace 在首个真实调用前只有 cold 工具面（资源能力未宣告）。
        // 指令面按「不适用」返回空，而不是用一次 `resources/list` 启动真实后端；
        // 冻结的 system prompt 因此不含远端工作区指令（本机 builtin 不受影响）。
        if self.remote_workspace_deferred() {
            tracing::info!(
                "instructions: remote workspace is still cold; instruction face stays unavailable until first real call"
            );
            return Ok((None, None));
        }
        let Some(handle) = self.capability_client("workspace") else {
            return Ok((None, None));
        };
        if !matches!(handle.status, ClientStatus::Connected)
            || !super::super::builtin::is_workspace_source(handle.source.as_ref())
        {
            return Ok((None, None));
        }
        let Some(peer) = handle.peer.clone() else {
            return Err(
                "builtin workspace instruction face is connected but the peer is unavailable"
                    .to_string(),
            );
        };
        // M9：`resources/list` 只是发现提示，**不证明正文已锁定**。首次采集
        // 出现不一致（已列出的指令资源读取失败）时只做一次有界重采集；仍不一致
        // 就返回明确的可重试准入错误，不提交半套冻结数据。
        let server = handle.name.clone();
        collect_with_single_recollect("workspace instruction face", || {
            self.collect_instruction_documents(&server, &peer)
        })
        .await
    }

    /// 一次 list→read 采集（main / local）；任一已列出资源读取失败即返回 `Err`。
    pub(super) async fn collect_instruction_documents(
        &self,
        server: &str,
        peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
    ) -> Result<(Option<String>, Option<String>), String> {
        use peri_acp_types::workspace_resources;
        use peri_acp_types::workspace_resources::INSTRUCTION_LOCAL_URI;
        use peri_acp_types::workspace_resources::INSTRUCTION_MAIN_URI;
        let resources = self
            .list_all_resources_cached(server, peer)
            .await
            .map_err(|error| format!("resources/list failed: {error}"))?;
        let mut main: Option<String> = None;
        let mut local: Option<String> = None;
        for resource in resources {
            // 只读固定的两条指令 URI（不按 scheme 泛化：其余 scheme 不在此面）。
            let uri = resource.uri.as_str();
            let is_main = uri == INSTRUCTION_MAIN_URI;
            let is_local = uri == INSTRUCTION_LOCAL_URI;
            if !is_main && !is_local {
                continue;
            }
            if workspace_resources::parse_instruction_uri(uri).is_none() {
                continue;
            }
            let (result, ticket) =
                self.read_resource_cached(server, uri, peer)
                    .await
                    .map_err(|error| {
                        format!("listed instruction resource {uri} could not be read: {error}")
                    })?;
            self.cache_verified_resource(server, ticket, &result).await;
            let Some(text) = result.contents.iter().find_map(|content| match content {
                ResourceContents::TextResourceContents { text, .. } => Some(text.clone()),
                _ => None,
            }) else {
                continue;
            };
            match (is_main, is_local) {
                (true, _) => main = Some(text),
                (_, true) => local = Some(text),
                _ => {}
            }
        }
        Ok((main, local))
    }

    pub(super) async fn refresh_local_project_instructions(
        &self,
        session_id: &str,
        cancel: &CancellationToken,
    ) -> Result<(), String> {
        // Without a descriptor-anchored local reader, keep the frozen text.
        if !cfg!(unix) || cancel.is_cancelled() || !self.is_open() {
            return Ok(());
        }
        let _refresh = self
            .project_instruction_refresh
            .try_lock()
            .map_err(|_| "another workspace instruction refresh is still in progress")?;
        let epoch = self
            .project_instruction_epoch
            .load(std::sync::atomic::Ordering::Relaxed);
        let Some(context) = self.builtin_instance_context() else {
            return Ok(());
        };
        // The unified builtin router can proxy its workspace capability.
        // Outer builtin transport identity alone does not prove a local provider.
        if context.workspace_remote
            || session_id.is_empty()
            || self.workspace_source_closed(&context.closed)
        {
            return Ok(());
        }
        let Some(handle) = self.capability_client_visible_to("workspace", Some(session_id)) else {
            return Ok(());
        };
        // A locally assembled handler, not a remotely selected workspace or a
        // same-name connection that claims to implement the workspace protocol.
        if !matches!(handle.source.as_ref(), Some(ConfigSource::Builtin { instance })
            if instance == "workspace" || builtin_mcp::is_v5_server_name(instance))
        {
            return Ok(());
        }
        if !matches!(handle.status, ClientStatus::Connected) {
            return Err("local workspace instruction provider is not connected".into());
        }
        let peer = handle
            .peer
            .as_ref()
            .ok_or("local workspace reader unavailable")?;
        let _permit = handle.call_gate.try_acquire().map_err(str::to_owned)?;
        let response = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(()),
            result = peri_time::timeout(Duration::from_secs(2),
                peer.read_resource(ReadResourceRequestParams::new(INSTRUCTION_REFRESH_URI))) => {
                result.map_err(|_| "workspace instruction refresh timed out".to_owned())?
                    .map_err(|_| "workspace instruction read failed (previous instructions kept)".to_owned())?
            },
        };
        let [ResourceContents::TextResourceContents { text, uri, .. }] =
            response.contents.as_slice()
        else {
            return Err("workspace returned no instruction snapshot".into());
        };
        if uri != INSTRUCTION_REFRESH_URI {
            return Err("workspace returned a mismatched instruction resource".into());
        }
        let snapshot: ProjectInstructionSnapshot = serde_json::from_str(text)
            .map_err(|_| "workspace returned an invalid instruction snapshot")?;
        if [&snapshot.main, &snapshot.local]
            .into_iter()
            .flatten()
            .any(|body| body.contains(peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY))
        {
            return Err("workspace instructions contain a reserved prompt boundary".into());
        }
        if cancel.is_cancelled() {
            return Ok(());
        }
        if !self
            .capability_client_visible_to("workspace", Some(session_id))
            .is_some_and(|current| Arc::ptr_eq(&handle, &current))
        {
            return Err("workspace reader changed during instruction refresh".into());
        }
        let mut overlays = self.project_instruction_overlays.write();
        if self
            .project_instruction_epoch
            .load(std::sync::atomic::Ordering::Relaxed)
            == epoch
            && self.is_open()
            && !cancel.is_cancelled()
        {
            overlays.insert(session_id.to_owned(), Arc::new(snapshot));
        }
        Ok(())
    }
}
