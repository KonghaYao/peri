//! 会话准备输入：准入之前的只读定格，装配与持久化消费同一对象。
//!
//! 与 `PreparedSession`（恢复准入结果：id/identity）不同——本结构是
//! **输入**定格：配置、插件聚合、运行环境、frozen 字节一次产出。准备阶段不启动
//! MCP/hook/cron，不创建 thread、不做 cache repair，也不写会话
//! 数据或本机登记；装配期不再重读配置/插件，也不再各取一份日期与环境探测。

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use peri_acp_types::plugin::{McpServerConfig, PluginLoadResult};
use peri_acp_types::skills::SkillRoot;

use crate::provider::{ConfigSource, LlmProvider, PeriConfig};
use crate::session::executor::FrozenSessionData;
use crate::session::frozen_snapshot;
use crate::transport::types::AcpError;

use super::assemble::{HostCapabilities, PreparedPlugins};
use super::workspace;
use super::AcpServerConfig;

/// legacy 接纳输入：新建与 fork 没有这一项。
///
/// 顶层字段（`configuration` / `plugin_data` / `frozen` / `frozen_encoded`）就是按
/// `saved_cwd` 构建的结果——不重复存第二份，避免同源双写；接纳竞争后 `frozen` 由
/// 接纳后按 winner 的持久字节重新定格（`prepare_restore`），其余字段不变。
#[derive(Debug, Clone)]
pub(crate) struct LegacyAdoptionInputs {
    /// 保存的绝对执行目录（不是调用方终端的 cwd）。
    pub(crate) saved_cwd: PathBuf,
}

/// 一次准备定格的配置事实：同一 cwd 复用 host 已装配视图，异目录只读一次
/// `ConfigSource::load_at`；provider 由该视图解析。
///
/// 装配（[`super::workspace::SessionEnvironment::assemble_with_frozen`]）显式消费它，
/// 因此装配期不会第二次读配置——「配置/插件/frozen 各一份」在类型上成立。
pub(crate) struct PreparedConfiguration {
    pub(crate) config_source: Arc<ConfigSource>,
    pub(crate) config: Arc<PeriConfig>,
    pub(crate) provider: LlmProvider,
    builtin_assembly_mode: peri_acp_types::builtin_mcp::BuiltinAssemblyMode,
}

impl PreparedConfiguration {
    fn new(
        config_source: Arc<ConfigSource>,
        config: Arc<PeriConfig>,
        provider: LlmProvider,
    ) -> Self {
        let builtin_assembly_mode = config_source
            .snapshot()
            .map(|snapshot| snapshot.builtin_assembly_mode())
            .unwrap_or_else(|| {
                let environment =
                    peri_config::source::read_environment(&[peri_config::mcp::MCP_BUILTIN_ENV])
                        .unwrap_or_default();
                peri_config::mcp::builtin_assembly_mode(&environment)
            });
        Self {
            config_source,
            config,
            provider,
            builtin_assembly_mode,
        }
    }

    pub(crate) fn builtin_assembly_mode(&self) -> peri_acp_types::builtin_mcp::BuiltinAssemblyMode {
        self.builtin_assembly_mode
    }
}

/// 会话准备输入（一次准备、后续只读消费）。
pub(crate) struct PreparedSessionInputs {
    /// 规范化后的执行目录。
    pub(crate) cwd: String,
    /// 宿主解析的 workspace root（kanban 看板根）；由各准入路径在 resolve 后填入。
    pub(crate) workspace_root: Option<PathBuf>,
    /// 部署以 bare 语义启动：kanban 在冻结期关闭（会话 cfg 不携带
    /// `workspace_assembly`，必须在准备输入定格）。
    pub(crate) workspace_bare: bool,
    /// Frozen from the deployment host before P4 switches to the session-local cfg.
    deployment_capabilities: HostCapabilities,
    /// 从同一 `ConfigSource` 读出并合并一次的配置视图。
    pub(crate) configuration: PreparedConfiguration,
    /// 一次加载的插件聚合（roots/commands/hooks/mcp）。
    pub(crate) plugin_data: Option<PluginLoadResult>,
    pub(crate) skill_roots: Vec<SkillRoot>,
    /// 准备期插件来源读取失败时，本会话的 MCP 来源也不得再次读盘。
    pub(crate) plugin_discovery_failed: bool,
    /// ACP session/new 准入后的暂存正文；冻结成功后移交独立 owner 字段。
    pub(crate) agent_instructions: Option<String>,
    /// MCP servers declared by the ACP client for this session.
    pub(crate) session_mcp_servers:
        std::collections::HashMap<String, peri_acp_types::plugin::McpServerConfig>,
    /// frozen 事实源：new/legacy 是本次构建产物，恢复路径是持久 blob 的注入结果。
    pub(crate) frozen: Option<FrozenSessionData>,
    /// 原始 snapshot 字节；本次部署追加的运行时限制不改写持久字节。
    pub(crate) frozen_encoded: Option<String>,
    /// 仅 legacy：取自保存的绝对 cwd。
    pub(crate) legacy: Option<LegacyAdoptionInputs>,
    /// 客户端预留的 root session ID（`session/new` 的 `_meta["peri.rootSessionId"]`）；
    /// `None` = 由宿主生成 UUIDv7。
    ///
    /// 只有部署级 opt-in 打开时才可能为 `Some`（解析/校验在 `handle_new`），且由发布段
    /// 一次消费：直接作为 P1 草稿的 `thread_id`，不先建后改名。
    pub(crate) reserved_session_id: Option<String>,
}

/// 插件发现结果：一次加载的聚合、技能根与失败标记。
type DiscoveredPlugins = (Option<PluginLoadResult>, Vec<SkillRoot>, bool);

/// frozen 的来源：新建/legacy 构建一次，fork 直接复用 source 的精确字节。
enum FrozenSource<'snapshot> {
    Build,
    Reuse(&'snapshot str),
}

impl PreparedSessionInputs {
    /// 新建会话准备（测试夹具）：无覆盖来源，冻结立即构建。
    ///
    /// 生产 new 路径必须走 [`Self::prepare_new_deferred`]——覆盖文档只能在 workspace
    /// activate 之后经 MCP 资源读取（J6/X8），这里不构成第二条静默重冻路径。
    #[cfg(test)]
    pub(crate) fn prepare_new(host: &AcpServerConfig, cwd: &str) -> Result<Self, AcpError> {
        let mut inputs = Self::prepare_scope(host, cwd, FrozenSource::Build, &HashMap::new())?;
        inputs.build_frozen_after_activation(host, HashMap::new(), &[], &Default::default())?;
        Ok(inputs)
    }

    pub(crate) fn prepare_new_deferred(
        host: &AcpServerConfig,
        cwd: &str,
    ) -> Result<Self, AcpError> {
        Self::prepare_scope(host, cwd, FrozenSource::Build, &HashMap::new())
    }

    /// legacy 首次接纳的**阶段一**：配置/插件/执行目录一次定格，**不构建 frozen**。
    ///
    /// `saved_cwd` 是登记事实（保存的绝对 cwd），配置/插件按本次解析出的执行目录
    /// `workspace_cwd` 定格（既有兼容语义）。frozen 必须等资源环境 bootstrap 并
    /// 读到内容后再定稿（`build_frozen_after_activation`），由接纳事务一次性写入
    /// —— 不允许先写空 frozen 再替换（write-once 语义）。
    pub(crate) fn prepare_legacy_deferred(
        host: &AcpServerConfig,
        saved_cwd: &str,
        workspace_cwd: &str,
    ) -> Result<Self, AcpError> {
        let mut inputs =
            Self::prepare_scope(host, workspace_cwd, FrozenSource::Build, &HashMap::new())?;
        inputs.legacy = Some(LegacyAdoptionInputs {
            saved_cwd: PathBuf::from(saved_cwd),
        });
        Ok(inputs)
    }

    /// 普通 fork 准备：复用 source 已持久化的精确 frozen 字节，不按当前日期/
    /// 目录重冻；配置与插件按 fork 目录定格一次。
    #[cfg(test)]
    pub(crate) fn prepare_fork(
        host: &AcpServerConfig,
        cwd: &str,
        source_snapshot: &str,
    ) -> Result<Self, AcpError> {
        Self::prepare_fork_with_servers(host, cwd, source_snapshot, &HashMap::new())
    }

    /// fork 生产入口：显式传入本次已解析的会话 MCP 声明，remote 判定与装配同源。
    pub(crate) fn prepare_fork_with_servers(
        host: &AcpServerConfig,
        cwd: &str,
        source_snapshot: &str,
        session_mcp_servers: &HashMap<String, McpServerConfig>,
    ) -> Result<Self, AcpError> {
        Self::prepare_scope(
            host,
            cwd,
            FrozenSource::Reuse(source_snapshot),
            session_mcp_servers,
        )
    }

    /// 恢复路径的准备（冷 load/resume/legacy 竞争后）：frozen **只接受持久 blob**。
    ///
    /// 与 [`Self::prepare_new`] 的唯一区别是事实源：这里解码已保存的字节（winner），
    /// 绝不按当前配置/日期重建——重建会把已发布的冻结输入换成当前目录状态
    /// （ARC-FROZEN-001）。配置与插件仍按同一条只读规则定格一次。
    #[cfg(test)]
    pub(crate) fn prepare_restore(
        host: &AcpServerConfig,
        cwd: &str,
        persisted_snapshot: &str,
    ) -> Result<Self, AcpError> {
        Self::prepare_restore_with_servers(host, cwd, persisted_snapshot, &HashMap::new())
    }

    /// restore 生产入口：显式传入本次已解析的会话 MCP 声明，remote 判定与装配同源。
    pub(crate) fn prepare_restore_with_servers(
        host: &AcpServerConfig,
        cwd: &str,
        persisted_snapshot: &str,
        session_mcp_servers: &HashMap<String, McpServerConfig>,
    ) -> Result<Self, AcpError> {
        Self::prepare_scope(
            host,
            cwd,
            FrozenSource::Reuse(persisted_snapshot),
            session_mcp_servers,
        )
    }

    /// 子线程保存的是根会话的原始冻结字节。冷恢复走主链装配，但不能因此把子线程
    /// 提升为新的协调器。委派仅来自活的父工具绑定，恢复时按叶子收窄当前会话；
    /// 不改写原始快照、看板或权限审批。普通可见 fork 仍是独立主会话。
    pub(crate) async fn restrict_restored_child(
        &mut self,
        host: &AcpServerConfig,
        id: &str,
    ) -> Result<(), AcpError> {
        let Some(frozen) = self.frozen.as_ref() else {
            return Ok(());
        };
        let meta = host
            .session_resources
            .load_session_meta(&id.to_owned())
            .await
            .map_err(workspace::resource_error)?;
        if !meta.hidden || meta.parent_thread_id.is_none() {
            return Ok(());
        }
        self.frozen = Some(crate::session::restored_child_context(frozen));
        Ok(())
    }

    /// 内容准入的冻结构建：运行环境在本函数内按**有效 Workspace 来源**定格
    /// （H3/D1，`workspace::frozen_runtime_env_with_source`）——调用方不再各自传入探测值，
    /// 避免远端 Workspace 会话冻结宿主环境冒充远端执行环境。
    ///
    /// `skill_catalog` = P4 内容准入期从 system 来源（builtin `workspace` 实例）
    /// 取到的技能元数据快照（W4b/F3）：空快照 = 技能面为空/不适用，不是错误。
    /// legacy 首次接纳等无执行环境的构造点传空快照（J5：不回落磁盘）。
    pub(crate) fn build_frozen_after_activation(
        &mut self,
        host: &AcpServerConfig,
        docs: HashMap<String, String>,
        skill_catalog: &[peri_acp_types::skills::SkillMetadata],
        instructions: &crate::session::executor::FrozenInstructions,
    ) -> Result<(), AcpError> {
        if self.frozen.is_some() {
            return Ok(());
        }
        let runtime_env = super::workspace::frozen_runtime_env_with_source(
            host,
            &self.configuration.config_source,
            &self.session_mcp_servers,
            &self.cwd,
        );
        // Vault 的执行路径只取宿主安装的 connector；普通远端沿用声明路径。
        let prompt_cwd = host
            .vault_workspace
            .as_ref()
            .map(|binding| binding.connector.workspace_path())
            .or_else(|| {
                self.session_mcp_servers
                    .get("workspace")
                    .and_then(|server| server.workspace_path.as_deref())
            })
            .unwrap_or(&self.cwd);
        let mut deployment_closed = self
            .deployment_capabilities
            .session_closures(self.workspace_bare);
        // 远端 / Vault / bare 没有宿主本地 workspace root：冻结期关闭 kanban，
        // 与 MCP 装配期的同一判定一致，防止 beta 开启时暴露不可执行的看板。
        if self.workspace_bare
            || super::workspace::workspace_is_remote_with_source(
                host,
                &self.configuration.config_source,
                &self.session_mcp_servers,
            )
        {
            deployment_closed.insert(crate::session::KANBAN_CAPABILITY.to_string());
        }
        // beta flag 投影：从本次选中的配置来源（快照）派生一次，随冻结载体传播
        // ——此后本会话（含 SubAgent）只消费该冻结值，执行路径不重读配置；生效项与
        // 来源层的装配诊断在会话环境装配点记录（`host/workspace.rs`）。
        let beta_flags = self.configuration.config_source.beta_flags();
        let mut frozen = host
            .session_manager
            .build_frozen_data_with_deployment_closure(
                &self.configuration.config,
                prompt_cwd,
                runtime_env.as_ref(),
                &beta_flags,
                docs,
                skill_catalog,
                instructions,
                &deployment_closed,
            );
        let mut context = frozen.v2_frozen().clone();
        context.builtin_assembly_mode = self.configuration.builtin_assembly_mode();
        if let Some(agent_instructions) = self.agent_instructions.as_deref() {
            context.external_instructions = Some(Arc::from(agent_instructions));
        }
        frozen =
            FrozenSessionData::from_frozen_parts(context, frozen.claude_local_md().map(Arc::from));
        let encoded = frozen_snapshot::encode_frozen_snapshot(&frozen).map_err(|error| {
            AcpError::new(-32603, format!("Frozen snapshot encode failed: {error}"))
        })?;
        self.frozen = Some(frozen);
        self.frozen_encoded = Some(encoded);
        self.agent_instructions = None;
        Ok(())
    }

    /// 装配消费的插件事实（与准备输入同源，不第二次发现）。
    pub(crate) fn plugins(&self) -> PreparedPlugins {
        PreparedPlugins {
            data: self.plugin_data.clone(),
            skill_roots: self.skill_roots.clone(),
            discovery_failed: self.plugin_discovery_failed,
        }
    }

    fn prepare_scope(
        host: &AcpServerConfig,
        cwd: &str,
        frozen_source: FrozenSource<'_>,
        session_mcp_servers: &HashMap<String, McpServerConfig>,
    ) -> Result<Self, AcpError> {
        let configuration = Self::resolve_configuration(host, cwd)?;
        // 先定格 frozen：恢复 / fork / legacy 复用路径的插件准入必须取自**同一份**
        // 持久决定，不能先按当轮 config 决定读不读插件目录（M6；ARC-FROZEN-001）。
        let (frozen, frozen_encoded) = match frozen_source {
            FrozenSource::Build => (None, None),
            FrozenSource::Reuse(snapshot) => {
                let frozen = frozen_snapshot::decode_frozen_snapshot(snapshot)
                    .map_err(workspace::workspace_error)?;
                // Keep persisted bytes intact for fork/CAS. The effective policy may narrow
                // them when another deployment opens this store, then re-judge the single
                // live beta exception (`coordinator-v1`) over the merged closure set.
                //
                // 当前 MetaHarness 的显式关闭是低成本能力限制：与部署关闭一起传入，
                // 重放只增不减，live coordinator on 不得把它们重新打开。
                let live_betas = configuration.config_source.beta_flags();
                let current_explicit_closed = crate::session::coordinator_explicit_closures(
                    &crate::session::policy_from_settings(
                        configuration.config.config.meta_harness.as_ref(),
                    )
                    .disabled_middlewares,
                );
                let remote = workspace::workspace_is_remote_with_source(
                    host,
                    &configuration.config_source,
                    session_mcp_servers,
                );
                let frozen = match &host.workspace_assembly {
                    Some(source) => source.capabilities.reconcile_frozen(
                        frozen,
                        source.bare,
                        remote,
                        &live_betas,
                        &current_explicit_closed,
                    ),
                    None => {
                        // hostless 路径没有部署关闭集，但当前配置来源仍可能把
                        // workspace 指向 remote；remote 关闭必须与 frozen/装配同源。
                        let mut deployment_closed = std::collections::HashSet::new();
                        if remote {
                            deployment_closed.insert(crate::session::KANBAN_CAPABILITY.to_string());
                        }
                        crate::session::apply_live_coordinator_flag(
                            frozen,
                            &live_betas,
                            &deployment_closed,
                            &current_explicit_closed,
                        )
                    }
                };
                (Some(frozen), Some(snapshot.to_owned()))
            }
        };
        let (plugin_data, skill_roots, plugin_discovery_failed) =
            Self::discover_plugins(host, cwd, frozen.as_ref(), configuration.config.as_ref())?;
        Ok(Self {
            cwd: cwd.to_owned(),
            workspace_root: None,
            workspace_bare: host
                .workspace_assembly
                .as_ref()
                .is_some_and(|source| source.bare),
            deployment_capabilities: host
                .workspace_assembly
                .as_ref()
                .map(|source| source.capabilities)
                .unwrap_or_default(),
            configuration,
            plugin_data,
            skill_roots,
            plugin_discovery_failed,
            agent_instructions: None,
            session_mcp_servers: session_mcp_servers.clone(),
            frozen,
            frozen_encoded,
            legacy: None,
            // 预留 ID 是**请求**输入，不进准备定格：只有 `handle_new` 在读参数后设置。
            reserved_session_id: None,
        })
    }

    fn resolve_configuration(
        host: &AcpServerConfig,
        cwd: &str,
    ) -> Result<PreparedConfiguration, AcpError> {
        let same_directory = host.workspace_assembly.as_ref().is_none_or(|source| {
            std::fs::canonicalize(&source.startup_cwd).ok().as_deref() == Some(Path::new(cwd))
        });
        if same_directory {
            return Ok(PreparedConfiguration::new(
                host.config_source.clone(),
                Arc::new(host.peri_config.read().clone()),
                host.provider.read().clone(),
            ));
        }
        let source = Arc::new(
            ConfigSource::load_at(Path::new(cwd), host.config_source.global_path().to_owned())
                .map_err(workspace::workspace_error)?,
        );
        let config = source.loaded_merged();
        let provider = LlmProvider::from_source(&source)
            .ok_or_else(|| AcpError::new(-32603, "No provider configured for session workspace"))?;
        Ok(PreparedConfiguration::new(
            source,
            Arc::new(config),
            provider,
        ))
    }

    /// 插件发现：session 级装配经**严格只读**入口一次加载，失败时记录诊断并
    /// 跳过插件来源（不生成合成清单、不写插件缓存），不阻止核心会话启动；
    /// host 级与 bare 沿用既有形状（无插件聚合）。
    ///
    /// M6：插件来源闭合位在本会话的准备期**先于任何读取**判定，且与装配面取
    /// **同一份决定**：`frozen` 存在（恢复 / fork / legacy 复用）时用持久快照的
    /// 关闭位（ARC-FROZEN-001：禁止回退当轮 config），不存在（新建，快照本次才
    /// 产出）时用即将冻结的 session-local 配置 `meta_harness`。关闭的会话不读
    /// 插件目录，也就不存在「先读进来再藏目录」的窗口。
    fn discover_plugins(
        host: &AcpServerConfig,
        cwd: &str,
        frozen: Option<&crate::session::executor::FrozenSessionData>,
        config: &PeriConfig,
    ) -> Result<DiscoveredPlugins, AcpError> {
        match host.workspace_assembly.as_ref() {
            None => Ok((None, host.plugin_skill_roots.clone(), false)),
            Some(source) if source.bare || !source.capabilities.plugins => {
                Ok((None, Vec::new(), false))
            }
            Some(_) => {
                // 严格只读发现：用户级 `.claude` 由装配面解析（HOME 优先的唯一
                // 权威在 `plugin::claude_home`，见 `assemble` 函数 doc），
                // 准备面只提供执行目录；准入（含「关闭 ⇒ 不读」）在装配面单点决定，
                // `frozen` 优先于当轮 config。
                let (data, discovery_failed) = match super::assemble::discover_prepared_plugins(
                    cwd, frozen, config,
                ) {
                    Ok(data) => (data, false),
                    Err(error) => {
                        tracing::warn!(%error, cwd, "Plugin discovery failed; continuing without plugins");
                        (None, true)
                    }
                };
                let skill_roots = data
                    .as_ref()
                    .map(|data| data.all_skill_roots.clone())
                    .unwrap_or_default();
                Ok((data, skill_roots, discovery_failed))
            }
        }
    }
}
