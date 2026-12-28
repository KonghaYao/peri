//! Admission and post-Compact read the same workspace resources.
//! Post-Compact reads the existing index and documents fresh, with verification.
use std::sync::Arc;

use peri_acp_types::{
    builtin_mcp,
    plugin::ConfigSource,
    workspace_resources::{
        digest_bytes, ProjectInstructionSnapshot, INSTRUCTION_INDEX_URI, INSTRUCTION_LOCAL_URI,
        INSTRUCTION_MAIN_URI, META_KEY_VERIFY_PROJECT_INSTRUCTIONS,
    },
};
use rmcp::model::{RequestMetaObject, ResourceContents};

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
        self.read_workspace_instruction_documents(&handle.name, &peer, false)
            .await
    }

    /// Admission discovers through the ordinary resource list. Post-Compact
    /// uses the existing instruction index to verify absence without calling
    /// the unified router's all-capability resources/list. Both consume only
    /// the same two instruction document URIs and share the retry/body path.
    async fn read_workspace_instruction_documents(
        &self,
        server: &str,
        peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
        fresh: bool,
    ) -> Result<(Option<String>, Option<String>), String> {
        let request_meta = fresh.then(|| {
            let mut meta = RequestMetaObject::default();
            meta.0 .0.insert(
                META_KEY_VERIFY_PROJECT_INSTRUCTIONS.to_owned(),
                serde_json::Value::Bool(true),
            );
            meta
        });
        collect_with_single_recollect("workspace instruction face", || async {
            let documents = if let Some(meta) = &request_meta {
                self.read_verified_instruction_index(server, peer, meta.clone())
                    .await?
            } else {
                self.list_all_resources_cached(server, peer)
                    .await
                    .map_err(|error| format!("resources/list failed: {error}"))?
                    .into_iter()
                    .filter_map(|resource| {
                        matches!(
                            resource.uri.as_str(),
                            INSTRUCTION_MAIN_URI | INSTRUCTION_LOCAL_URI
                        )
                        .then_some((resource.uri, None))
                    })
                    .collect()
            };
            let mut main = None;
            let mut local = None;
            for (uri, expected_digest) in documents {
                let (result, ticket) = self
                    .read_resource_with_meta(server, &uri, peer, request_meta.clone())
                    .await
                    .map_err(|_| format!("listed instruction resource {uri} could not be read"))?;
                self.cache_verified_resource(server, ticket, &result).await;
                let text = if let Some(expected) = expected_digest {
                    let text = verified_text(&result, &uri)?;
                    if digest_bytes(text.as_bytes()) != expected {
                        return Err(format!(
                            "workspace instruction resource {uri} changed during the read"
                        ));
                    }
                    Some(text.to_owned())
                } else {
                    result.contents.iter().find_map(|content| match content {
                        ResourceContents::TextResourceContents { text, .. } => Some(text.clone()),
                        _ => None,
                    })
                };
                match uri.as_str() {
                    INSTRUCTION_MAIN_URI => main = text,
                    INSTRUCTION_LOCAL_URI => local = text,
                    _ => return Err("workspace returned an unknown instruction resource".into()),
                }
            }
            Ok((main, local))
        })
        .await
    }

    async fn read_verified_instruction_index(
        &self,
        server: &str,
        peer: &rmcp::service::Peer<rmcp::service::RoleClient>,
        meta: RequestMetaObject,
    ) -> Result<Vec<(String, Option<String>)>, String> {
        let (result, _) = self
            .read_resource_with_meta(server, INSTRUCTION_INDEX_URI, peer, Some(meta))
            .await
            .map_err(|_| "workspace instruction index verification failed".to_owned())?;
        let index: InstructionIndex =
            serde_json::from_str(verified_text(&result, INSTRUCTION_INDEX_URI)?)
                .map_err(|_| "workspace returned an invalid instruction index".to_owned())?;
        if index.documents.len() != 2 {
            return Err("workspace instruction index did not describe both documents".into());
        }
        let mut result = Vec::new();
        for uri in [INSTRUCTION_MAIN_URI, INSTRUCTION_LOCAL_URI] {
            let mut matches = index.documents.iter().filter(|item| item.uri == uri);
            let item = matches
                .next()
                .ok_or("workspace instruction index is incomplete")?;
            if matches.next().is_some() || item.present != item.digest.is_some() {
                return Err("workspace instruction index is inconsistent".into());
            }
            if item.present {
                result.push((uri.to_owned(), item.digest.clone()));
            }
        }
        Ok(result)
    }

    pub(super) async fn read_local_compact_inputs(
        &self,
        session_id: &str,
        enabled: &std::collections::HashSet<String>,
    ) -> Result<
        (
            ProjectInstructionSnapshot,
            std::collections::HashMap<String, String>,
        ),
        String,
    > {
        if !cfg!(unix) || !self.is_open() {
            return Err("unsupported workspace".into());
        }
        let _refresh = self
            .project_instruction_refresh
            .try_lock()
            .map_err(|_| "another workspace instruction refresh is still in progress")?;
        let epoch = self
            .project_instruction_epoch
            .load(std::sync::atomic::Ordering::Relaxed);
        let Some(context) = self.builtin_instance_context() else {
            return Err("local workspace unavailable".to_owned());
        };
        // The unified builtin router can proxy its workspace capability.
        // Outer builtin transport identity alone does not prove a local provider.
        if context.workspace_remote
            || session_id.is_empty()
            || self.workspace_source_closed(&context.closed)
        {
            return Err("local workspace unavailable".to_owned());
        }
        let Some(handle) = self.capability_client_visible_to("workspace", Some(session_id)) else {
            return Err("local workspace unavailable".to_owned());
        };
        // A locally assembled handler, not a remotely selected workspace or a
        // same-name connection that claims to implement the workspace protocol.
        if !matches!(handle.source.as_ref(), Some(ConfigSource::Builtin { instance })
            if instance == "workspace" || builtin_mcp::is_v5_server_name(instance))
        {
            return Err("local workspace unavailable".to_owned());
        }
        if !matches!(handle.status, ClientStatus::Connected) {
            return Err("local workspace instruction provider is not connected".into());
        }
        let peer = handle
            .peer
            .as_ref()
            .ok_or("local workspace reader unavailable")?;
        let _permit = handle.call_gate.try_acquire().map_err(str::to_owned)?;
        let (main, local) = self
            .read_workspace_instruction_documents(&handle.name, peer, true)
            .await?;
        let mut docs = std::collections::HashMap::new();
        use peri_acp_types::workspace_resources::{
            meta_uri, META_KEY_DIGEST, META_KEY_SECTION_ABSENT,
        };
        for id in enabled {
            let uri = meta_uri(id).ok_or("invalid workspace section id")?;
            let mut request = RequestMetaObject::default();
            request
                .0
                 .0
                .insert(META_KEY_VERIFY_PROJECT_INSTRUCTIONS.to_owned(), true.into());
            let (result, _) = self
                .read_resource_with_meta(&handle.name, &uri, peer, Some(request))
                .await
                .map_err(|_| "workspace section verification failed")?;
            let text = verified_text(&result, &uri)?;
            let [ResourceContents::TextResourceContents {
                meta: Some(source), ..
            }] = result.contents.as_slice()
            else {
                return Err("missing section provenance".into());
            };
            if source.get(META_KEY_DIGEST).and_then(|v| v.as_str())
                != Some(digest_bytes(text.as_bytes()).as_str())
            {
                return Err("workspace section digest mismatch".into());
            }
            match source
                .get(META_KEY_SECTION_ABSENT)
                .and_then(|v| v.as_bool())
            {
                Some(true) if text.is_empty() => (),
                Some(false) => {
                    docs.insert(id.clone(), text.to_owned());
                }
                _ => return Err("ambiguous workspace section status".into()),
            }
        }
        let snapshot = ProjectInstructionSnapshot { main, local };
        if [&snapshot.main, &snapshot.local]
            .into_iter()
            .flatten()
            .any(|body| body.contains(peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY))
        {
            return Err("workspace instructions contain a reserved prompt boundary".into());
        }
        if !self
            .capability_client_visible_to("workspace", Some(session_id))
            .is_some_and(|current| Arc::ptr_eq(&handle, &current))
        {
            return Err("workspace reader changed during instruction refresh".into());
        }
        if self
            .project_instruction_epoch
            .load(std::sync::atomic::Ordering::Relaxed)
            != epoch
            || !self.is_open()
        {
            return Err("workspace changed during refresh".into());
        }
        Ok((snapshot, docs))
    }
}

#[derive(serde::Deserialize)]
struct InstructionIndex {
    documents: Vec<InstructionIndexEntry>,
}

#[derive(serde::Deserialize)]
struct InstructionIndexEntry {
    uri: String,
    present: bool,
    digest: Option<String>,
}

fn verified_text<'a>(
    result: &'a rmcp::model::ReadResourceResult,
    expected: &str,
) -> Result<&'a str, String> {
    let [ResourceContents::TextResourceContents {
        text, uri, meta, ..
    }] = result.contents.as_slice()
    else {
        return Err(format!(
            "workspace did not return a single instruction resource {expected}"
        ));
    };
    if uri != expected
        || meta
            .as_ref()
            .and_then(|meta| meta.get(META_KEY_VERIFY_PROJECT_INSTRUCTIONS))
            .and_then(serde_json::Value::as_bool)
            != Some(true)
    {
        return Err(format!(
            "workspace did not verify instruction resource {expected}"
        ));
    }
    Ok(text)
}
