//! Implementation of the APIs re-exported by the parent module.

use peri_acp_types::meta_harness::{AssemblyPlan, ChainSlot, ExecutionProfile};

use super::{
    assemble, task_scope, AcpError, AcpServerConfig, Arc, BindingRecheck, McpBuiltinWorkspaceState,
    ResolvedWorkspace, SessionResourceError, ThreadId,
};

#[path = "session_environment/policy.rs"]
mod policy;
pub(crate) use policy::{configured_remote_workspace, frozen_runtime_env, workspace_is_remote};

pub(super) enum SessionEndState {
    Pending,
    Running(tokio::task::JoinHandle<()>),
    Finished,
    Skipped,
    Failed,
}

/// 会话执行目录与 host 解析的 workspace root（board 看板根）。
pub(crate) struct SessionWorkspaceScope<'a> {
    pub(crate) cwd: &'a str,
    pub(crate) root: Option<&'a std::path::Path>,
}

pub(crate) struct SessionEnvironment {
    pub(crate) cfg: AcpServerConfig,
    pub(super) activation: tokio_util::sync::CancellationToken,
    /// session 生命周期令牌：canonical idle 执行（App 回调 / Host invoke）的取消父。
    ///
    /// 与 [`Self::activation`] **不是同一个事实**：`activation` 是池初始化哨兵
    /// （语义「会话已装配」，创建期 `activate()` 即取消，池初始化等它），本令牌只在
    /// [`Self::shutdown`] 取消。二者混用会让 idle 执行的子令牌自出生即取消——
    /// `CancellationToken::child_token()` 对已取消父返回**立即取消**的子节点，而
    /// 审批 hook 走 `biased` select（取消优先于 hook 结果）⇒ 审批永不发出、
    /// outcome 落 `OutcomeUnknown`，App 回调与 Host invoke 在生产装配下全不可用。
    pub(super) session_lifetime: tokio_util::sync::CancellationToken,
    /// session-owned 交互门：本环境的 router 借用它，`SessionState.interaction_gate`
    /// 也借用同一 `Arc`（一个 session 恰好一把门，跨轮共享）。
    pub(super) interaction_gate: Arc<tokio::sync::Mutex<()>>,
    /// session-owned 交互路由（按可信归属选审批 endpoint；投递失败原因的诚实产出点：
    /// `NoOnlineEndpoint` / `OwnerUnmatched` / `AttachmentDetached`，见 `interaction_router.rs`）。
    ///
    /// canonical 调用入口由本环境的 relay（`cfg.mcp_apps_relay`）持有，本结构不再
    /// 另存句柄（无第二消费者即不新增访问面）。
    pub(super) interaction_router: Arc<super::super::interaction_router::SessionInteractionRouter>,
    pub(super) task_owner: tokio::sync::Mutex<task_scope::HostTaskOwner>,
    pub(super) mcp_owner: tokio::sync::Mutex<Box<dyn peri_acp_types::ports::McpTaskOwnerPort>>,
    pub(super) session_id: String,
    pub(crate) mcp_control_enabled: bool,
    local_workspace_enabled: bool,
    /// `SkillsMiddleware` 关闭位：显式功能关闭，不是按 server 名过滤。
    pub(super) skills_face_closed: bool,
    pub(super) cwd: String,
    pub(super) end_hooks: tokio::sync::Mutex<SessionEndState>,
    pub(super) cleanup_tasks: Arc<dyn peri_acp_types::tasks::TaskManager>,
    /// ACP 会话自身的后台任务管理器；Workspace Bash 使用 MCP 侧独立 owner。
    pub(super) task_manager: Arc<dyn peri_acp_types::tasks::TaskManager>,
    /// session-owned canonical 调用入口（App 回调 / Host invoke / workflow 脚本
    /// 工具通道共用同一实例与同一管线）。
    ///
    /// 装配点是**注入**取消父的地方，只读环境自己新建的令牌看不到「注入错了哪根」；
    /// 测试据此断言它**实际持有**的取消父状态（[`Self::session_invocation_cancelled`]）。
    /// 生产环境保留句柄供 workflow consumer 注入 `WorkflowToolInvoker`：工具通道必须
    /// 复用同一 canonical 入口，不另建第二套审批 / 解析实现。
    pub(super) session_invocation:
        Option<Arc<peri_middlewares::mcp::session_invocation::SessionInvocationService>>,
    /// 送进 builtin 实例上下文的那份 A24 关闭集（订阅建立门的唯一输入）。
    ///
    /// 生产运行不读它（关闭集已随上下文一次注入 pool），
    /// 保留副本只为让「装配派生自哪份 frozen」**可断言**——冷恢复的装配必须等于持久
    /// blob 的投影，而不是当轮配置/目录状态的投影（ARC-FROZEN-001）。
    #[cfg(test)]
    pub(super) builtin_closed: std::collections::BTreeSet<String>,
    pub(super) board_input: Option<peri_mcp_board::BoardInstanceInput>,
    /// 宿主/窗口级 Board 窗口身份持有者（由 host SessionManager 共享克隆而来）。
    pub(super) board_window: peri_mcp_board::WindowInstance,
    /// 本会话 `(board, session)` 唤醒所有权租约：start 时先取得并交给 consumer，
    /// stop 等 consumer 排空后再释放。
    pub(super) board_wake: parking_lot::Mutex<Option<peri_mcp_board::BoardWake>>,
    pub(super) board_consumer:
        parking_lot::Mutex<Option<crate::host::board_consumer::BoardTaskConsumer>>,
    /// builtin `workflow` 实例的运行时槽位（会话就绪后绑定，见
    /// [`Self::bind_workflow_runtime`]）；`None` = 本环境未注入该槽位。
    pub(super) workflow_input: Option<peri_mcp_workflow::WorkflowInstanceInput>,
    /// 宿主侧 workflow 任务消费者（P3 接线；随会话关闭收口，design §5.5）。
    pub(super) workflow_consumer:
        parking_lot::Mutex<Option<crate::host::workflow_consumer::WorkflowTaskConsumer>>,
    pub(super) workflow_projection:
        parking_lot::Mutex<Option<crate::host::workflow_projection::WorkflowProjection>>,
}

/// 测试观察面：会话环境 shutdown 事件（session_id）。
///
/// 环境在失败路径上被排空后即丢弃，外部无法再读到它；这里记录「哪个会话的环境
/// 被 shutdown」，供生命周期守卫测试断言（与 `builtin_closed` 同类测试观察面）。
#[cfg(test)]
pub(super) static SHUTDOWN_OBSERVATIONS: std::sync::OnceLock<std::sync::Mutex<Vec<String>>> =
    std::sync::OnceLock::new();

/// 读取并清空 shutdown 观察记录（测试用）。
#[cfg(test)]
pub(crate) fn take_shutdown_observations() -> Vec<String> {
    let mutex = SHUTDOWN_OBSERVATIONS.get_or_init(|| std::sync::Mutex::new(Vec::new()));
    std::mem::take(&mut *mutex.lock().unwrap())
}

impl SessionEnvironment {
    /// 冻结期技能清单快照（W4b / F3）：内容准入期按 **skills 能力**聚合本会话
    /// 可见连接（builtin `workspace`、WorkspaceRemote、sandbox 等），供冻结
    /// system prompt 的技能摘要渲染。
    ///
    /// 判定链：
    /// - `SkillsMiddleware` 关闭位为真 ⇒ `Ok(空)`：显式功能关闭，不发起
    ///   `skills/list`（这是功能开关，不是按 server 名过滤）；
    /// - 池未装配 ⇒ `Ok(空)`；
    /// - 等待 System MCP 收口（或 10s 上界），然后调用
    ///   [`peri_acp_types::ports::McpPoolPort::read_skills_catalog`] 聚合当前已连接
    ///   的 skills-capable server；普通 MCP 不是启动依赖，不参与该等待（不可达
    ///   的普通 transport 不得拖住会话创建）；
    /// - host-assigned system workspace 读取失败 ⇒ `Err`（调用方 fail-closed）；
    ///   其他 server 读取失败 ⇒ 中间件记录诊断并继续（不静默）。
    ///
    /// 全程 `await`，不 `block_on`（ARC-MIDDLEWARE-CAPABILITY-001 的
    /// 「异步工作在明示生命周期阶段完成」）。
    pub(crate) async fn read_skill_catalog(
        &self,
    ) -> Result<Vec<peri_acp_types::skills::SkillMetadata>, AcpError> {
        let Some(pool) = self.cfg.mcp_pool.as_ref() else {
            return Ok(Vec::new());
        };
        if self.skills_face_closed {
            return Ok(Vec::new());
        }
        let deadline = peri_time::monotonic_now() + std::time::Duration::from_secs(10);
        loop {
            let phase = pool.snapshot()["systemPhase"]
                .as_str()
                .unwrap_or("pending")
                .to_owned();
            if phase != "pending" || peri_time::monotonic_now() >= deadline {
                return pool
                    .read_skills_catalog(&self.session_id)
                    .await
                    .map_err(|error| AcpError::new(-32603, error));
            }
            peri_time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// 冻结期项目指令读取（W5/E15）：内容准入期从 **system 来源**
    /// （builtin `workspace` 实例）读 `peri-instruction://workspace/{main|local}`，
    /// 供冻结 system prompt 之前的指令段使用。
    ///
    /// 与 [`Self::read_meta_docs`] / [`Self::read_skill_catalog`] 同一
    /// 节奏与同一判定链（P4，activate 之后、`commit_frozen` 之前）：
    /// - 池未装配 / 句柄未出现且池初始化已收口 / 实例被 A24 关闭集关闭 ⇒
    ///   `Ok(默认空)`：指令面不适用，**不是失败**（X4/X5），也不回落磁盘
    ///   （J5 后宿主已无指令 FS 读取点）；
    /// - 句柄已连接但读取失败 ⇒ `Err`：system 已声明且被选中的投递失败
    ///   fail-closed（J2 补偿：调用方排空环境并撤销未发布的创建）；
    /// - 有界等待（同技能面的 10s 上界，同进程 builtin 握手毫秒级）：全程
    ///   `await`，不 `block_on`（ARC-MIDDLEWARE-CAPABILITY-001）。
    pub(crate) async fn read_workspace_instructions(
        &self,
    ) -> Result<crate::session::executor::FrozenInstructions, AcpError> {
        let Some(pool) = self.connected_workspace_pool().await else {
            return Ok(Default::default());
        };
        let (main, local) = pool
            .read_builtin_workspace_instructions()
            .await
            .map_err(|error| AcpError::new(-32603, error))?;
        Ok(crate::session::executor::FrozenInstructions { main, local })
    }

    /// 测试夹具入口：按当前目录状态**新构建**一份准备输入再装配。
    ///
    /// 生产不可达：恢复路径必须显式消费持久 blob（[`Self::assemble_prepared`] +
    /// `PreparedSessionInputs::prepare_restore`），new/legacy 走 `handle_new` /
    /// `prepare_for_restore` 的已定格输入。保留它只为测试可以省去准备步骤；
    /// `cfg(test)` 让「装配期第二次构建 frozen」这条路径在发布构建里不存在。
    #[cfg(test)]
    pub(crate) async fn assemble(
        host: &AcpServerConfig,
        cwd: &str,
        session_id: &str,
    ) -> Result<Option<Arc<Self>>, AcpError> {
        if host.workspace_assembly.is_none() {
            return Ok(None);
        }
        let inputs = super::super::prepared::PreparedSessionInputs::prepare_new(host, cwd)?;
        Self::assemble_prepared(host, &inputs, session_id).await
    }

    pub(crate) async fn assemble_prepared_without_frozen(
        host: &AcpServerConfig,
        inputs: &super::super::prepared::PreparedSessionInputs,
        session_id: &str,
    ) -> Result<Option<Arc<Self>>, AcpError> {
        Self::assemble_with_frozen(
            host,
            SessionWorkspaceScope {
                cwd: &inputs.cwd,
                root: inputs.workspace_root.as_deref(),
            },
            session_id,
            None,
            &inputs.plugins(),
            &inputs.configuration,
            &inputs.session_mcp_servers,
        )
        .await
    }

    /// 装配期不第二次 `ConfigSource::load_at`、不第二次加载插件、不构建第二份 frozen。
    ///
    /// MCP / hooks 与 OAuth 消费者仍在本函数内创建（顺序不变）；调用方
    /// 已完成会话准入校验，准备阶段本身不启动这些资源。
    pub(crate) async fn assemble_prepared(
        host: &AcpServerConfig,
        inputs: &super::super::prepared::PreparedSessionInputs,
        session_id: &str,
    ) -> Result<Option<Arc<Self>>, AcpError> {
        // 装配是消费者：frozen / 插件 / 配置全部取自同一份准备输入（ARC-FROZEN-001 的
        // 同源收口）；恢复路径的输入由 `prepare_restore` / winner 注入定格，不在这里重建。
        Self::assemble_with_frozen(
            host,
            SessionWorkspaceScope {
                cwd: &inputs.cwd,
                root: inputs.workspace_root.as_deref(),
            },
            session_id,
            inputs.frozen.as_ref(),
            &inputs.plugins(),
            &inputs.configuration,
            &inputs.session_mcp_servers,
        )
        .await
    }

    /// 同源装配：frozen 与插件由调用方**显式给定**，装配期不构建 frozen。
    ///
    /// `frozen` 是唯一事实源：new/legacy 是本次准备产物，恢复路径是持久 blob 的解码视图
    /// （winner）；`plugins` 是同一份准备输入的插件聚合；`configuration` 是同一份配置
    /// 视图。MCP / hooks 与 OAuth 消费者仍在本函数内创建（顺序不变）；调用方必须
    /// 已完成会话准入校验，准备阶段本身不启动这些资源。
    pub(crate) async fn assemble_with_frozen(
        host: &AcpServerConfig,
        workspace: SessionWorkspaceScope<'_>,
        session_id: &str,
        frozen: Option<&crate::session::executor::FrozenSessionData>,
        plugins: &super::super::assemble::PreparedPlugins,
        configuration: &super::super::prepared::PreparedConfiguration,
        session_mcp_servers: &std::collections::HashMap<
            String,
            peri_acp_types::plugin::McpServerConfig,
        >,
    ) -> Result<Option<Arc<Self>>, AcpError> {
        let Some(source) = host.workspace_assembly.as_ref() else {
            return Ok(None);
        };
        let workspace_id = host
            .session_resources
            .session_workspace_id(&session_id.to_owned())
            .await
            .map_err(|error| AcpError::new(-32603, error.to_string()))?;
        // 配置视图与执行目录来自准备阶段定格的同一份输入：本函数不第二次
        // `ConfigSource::load_at`、不第二次解析 provider（`prepare_new` 的
        // `resolve_configuration` 已按「同目录复用 host 视图 / 异目录只读一次」定过格）。
        let cwd = workspace.cwd.to_owned();
        // ACP 会话任务仍由 SessionManager 登记；Workspace Bash owner 独立，
        // 通过 MCP Tasks 回执和订阅与本会话通信。
        let task_manager = host.session_manager.new_session_task_manager();
        // One closure set governs the tool chain, MCP subscriptions and resource discovery.
        // Restores and forks only use frozen flags, never the current settings.
        let mut disabled_middlewares: std::collections::HashSet<String> = match frozen {
            Some(frozen) => frozen.meta_harness().disabled_middlewares.clone(),
            None => {
                crate::session::policy_from_settings(
                    configuration.config.config.meta_harness.as_ref(),
                )
                .disabled_middlewares
            }
        };
        // The MCP pool starts before a new session has a durable snapshot. Apply
        // the same deployment ceiling here, including on direct snapshot restores.
        disabled_middlewares.extend(source.capabilities.session_closures(source.bare));
        // 新会话的 MCP 环境早于 frozen 构建；这里必须应用同一 beta 策略，否则
        // flag 关闭时首个模型请求仍会看到 board 工具。远端 / Vault / bare 在
        // 冻结期关闭 board，装配期先按同一事实注入关闭位。
        let beta_flags = match frozen {
            Some(frozen) => frozen.v2_frozen().beta_flags.clone(),
            None => configuration.beta_flags(),
        };
        let builtin_mode = frozen.map_or_else(
            || configuration.builtin_assembly_mode(),
            |frozen| frozen.v2_frozen().builtin_assembly_mode,
        );
        if workspace.root.is_none()
            || builtin_mode == peri_acp_types::builtin_mcp::BuiltinAssemblyMode::Disabled
        {
            disabled_middlewares.insert(crate::session::BOARD_CAPABILITY.to_owned());
        }
        let workspace_remote = policy::apply_board_policy(
            &mut disabled_middlewares,
            host,
            &configuration.config_source,
            session_mcp_servers,
            source.bare,
            &beta_flags,
        );
        let capabilities = source
            .capabilities
            .limit_session_sources(&disabled_middlewares);
        let no_plugins = assemble::PreparedPlugins::default();
        let plugins = if capabilities.plugins && !source.bare {
            plugins
        } else {
            &no_plugins
        };
        // Only pass roots and resource policy. The workspace MCP provider owns discovery.
        let disable_bundled = configuration
            .config_source
            .resource_configuration()
            .map(|resources| resources.disable_bundled_skills)
            .unwrap_or(true);
        let workspace_resources = super::super::workspace_resources::workspace_resources_input(
            &cwd,
            plugins,
            configuration
                .config
                .config
                .claude_md_excludes
                .as_deref()
                .unwrap_or_default(),
            disable_bundled,
        );
        let plan = AssemblyPlan::new(&disabled_middlewares, ExecutionProfile::Main);
        let mcp_enabled = plan.contains(ChainSlot::Mcp);
        let vault_workspace = host.vault_workspace.clone();
        if let Some(binding) = &vault_workspace {
            if binding.root_id != session_id
                || !mcp_enabled
                || session_mcp_servers.contains_key(peri_middlewares::mcp::VAULT_WORKSPACE_NAME)
            {
                return Err(AcpError::new(-32010, "Vault workspace binding rejected"));
            }
        }
        let builtin_closed =
            peri_middlewares::assembly::builtin_closed_instances(&disabled_middlewares);
        let local_workspace_enabled = mcp_enabled
            && capabilities.builtin_mcp
            && !workspace_remote
            && !builtin_closed.contains("workspace");
        // ── beta flag（设计 §消费契约）──
        //
        // 恢复 / fork 复用持久 blob 的字节；**新建**会话此时 frozen 尚未构建
        // （`prepared.build_frozen_after_activation` 在本环境装配之后），投影取自
        // 同一份选中的配置来源——它与随后冻结的值同源，装配期只读一次。
        // 本层不回退当轮 `peri_config`。生效项在这里记录一次（flag id + 来源层），供诊断。
        for (id, origin) in beta_flags.enabled() {
            tracing::info!(flag = %id, origin = ?origin, "beta flag enabled for session");
        }
        let skills_face_closed = !plan.contains(ChainSlot::Skills);
        // M6：插件来源闭合位与上面两个是同**一份** disabled 集合的投影（链槽
        // 装配的跳过判据、资源 roots / 命令 / hooks / MCP 合并 / 继承面的派生
        // 与 `PluginSourceAdmission` 引用同一常量，不在别处第三次读配置）。
        let plugin_face_closed =
            peri_middlewares::assembly::plugin_face_closed(&disabled_middlewares);
        #[cfg(test)]
        let closed_for_test = builtin_closed.clone();
        // 双轨期（P3–P5）：builtin `workflow` 实例的运行时槽位。运行时由会话旧链在
        // session/new / restore / fork 构造（其执行依赖来自该时点才冻结的会话数据，
        // 早于本点不可得），环境装配返回后经 `bind_workflow_runtime` 绑定**同一份**
        // 实例——MCP 面与旧链共享同一状态（`Arc::ptr_eq` 可观察）。
        let workflow_input = peri_mcp_workflow::WorkflowInstanceInput::slot();
        let board_input = policy::board_input(
            workspace.root,
            session_id,
            local_workspace_enabled,
            &builtin_closed,
        )?;
        let input = assemble::HostAssemblyInput {
            provider: configuration.provider.clone(),
            peri_config: Arc::new(parking_lot::RwLock::new((*configuration.config).clone())),
            config_source: configuration.config_source.clone(),
            permission_mode: {
                // 会话级模式是部署模式的副本；外部 MCP 审批范围是**声明事实**，
                // 必须一起继承，否则会话链看不到调用方声明的审批绑定。
                let session_mode = peri_acp_types::permission::SharedPermissionMode::new(
                    host.permission_mode.load(),
                );
                session_mode.copy_mcp_approval_servers_from(&host.permission_mode);
                session_mode
            },
            session_resources: host.session_resources.clone(),
            workspace_id,
            // 会话级装配：这里不是部署 owner，拿不到也不持有全局关闭权。
            session_store_shutdown: None,
            cwd: cwd.clone(),
            bare: source.bare,
            board_input: board_input.clone(),
            workspace_remote,
            // 部署级 opt-in 原样继承：同一部署的会话 MCP 池按同一 workspace 语义装配。
            lazy_workspace: host.lazy_workspace,
            drive_cron_tick: source.drive_cron_tick,
            builtin_assembly_mode: Some(builtin_mode),
            workspace_input: None,
            workspace_resources: Some(workspace_resources),
            workflow_input: Some(workflow_input.clone()),
            builtin_closed,
            skills_face_closed,
            plugin_face_closed,
            // 部署级授权原样继承：会话级 cfg 不处理 `session/new`，但同源是唯一口径。
            reserved_root_session_id: host.reserved_root_session_id,
            prepared_plugins: Some(plugins.clone()),
            session_mcp_servers: Some(session_mcp_servers.clone()),
        };
        let activation = tokio_util::sync::CancellationToken::new();
        // session 生命周期令牌：与装配哨兵同点创建，但**不随 `activate()` 取消**
        // （取消只发生在 `shutdown()`），故 idle 执行的取消父在会话存活期内始终有效。
        let session_lifetime = tokio_util::sync::CancellationToken::new();
        let mut cfg = assemble::assemble_server_config_with_mcp_profile(
            input,
            source.mcp_profile.clone(),
            true,
            Some(activation.clone()),
            capabilities,
            vault_workspace,
        )
        .await;
        cfg.session_manager
            .share_registry_with(&host.session_manager);
        cfg.controller = host.controller.clone();
        cfg.langfuse_session = host.langfuse_session.clone();
        cfg.stdio_command_filter = host.stdio_command_filter;
        cfg.model_transport_route = host.model_transport_route.clone();
        let task_owner = cfg.host_task_owner.take().expect("session resource owner");
        let mcp_owner = cfg
            .mcp_task_owner
            .take()
            .expect("session MCP resource owner");
        // Session OAuth keeps the existing host event transport, while callbacks remain
        // attached to this workspace's MCP pool.
        if let (Some(mut events), Some(host_tx)) =
            (cfg.oauth_event_rx.take(), host.oauth_event_tx.clone())
        {
            let shutdown = cfg.host_task_spawner.shutdown_token();
            let session_id = session_id.to_owned();
            let _ = cfg.host_task_spawner.spawn(task_scope::HostTaskOwnerKind::Session, task_scope::HostTaskKind::OAuthConsumer, async move {
                loop { tokio::select! {
                    _ = shutdown.cancelled() => break,
                    event = events.recv() => match event {
                        Some(event) => { if host_tx.send(crate::event::oauth::HostOAuthEvent::Session { session_id: session_id.clone(), event: Box::new(event) }).is_err() { break; } }
                        None => break,
                    }
                }}
            });
        }
        // ── W5 / P0：冻结目录的**定点绑定**（此处而不是别处）──
        //
        // 本函数是 new / load / resume / fork 的**共同装配点**，而冻结渲染发生在
        // 它返回之后（`session_lifecycle.rs` 在装配后取 `env.cfg` 调
        // `prepared.rs::build_frozen_after_activation` → `session/frozen.rs` 经
        // 目录端口渲染 `{{available_agents}}`）：不在这里补齐，会话创建期的目录
        // 恒为空。turn 级装配 bind（`assembly/preparation.rs`）要等首轮才发生，
        // 两者是同一份 registry 形状、覆盖式（最后一次生效）。恢复路径复用持久
        // blob 的渲染结果，提前绑定只是同形覆盖，不改变可见性。
        // 无 MCP 装配（`mcp_pool = None`）不调用本函数；端口存在但类型不符 ⇒
        // 显式 Err（不生成空目录，也不回落降级实例）。
        if let Some(pool) = cfg
            .mcp_pool
            .as_ref()
            .filter(|_| plan.contains(ChainSlot::SubAgent))
        {
            peri_middlewares::host_ports::bind_agent_catalog_from_pool(
                &cfg.agent_catalog,
                pool,
                session_id,
                &disabled_middlewares,
            )
            .map_err(|error| AcpError::new(-32603, error.to_string()))?;
        }
        // ── session-owned 交互路由 + canonical 调用入口（S4/S5 接线）──
        //
        // 装配顺序说明：`SessionInvocationService` 需要 session 身份（请求 / record
        // 归属校验、准入视图过滤、会话关闭撤销），而 `assemble_server_config_*` 不知道
        // session id；因此本环境装配点（同一份池、同一份 disabled 集合、同一份
        // provider 快照）是这两个 session 级对象与 relay 的**唯一**构造点。
        // relay 在此处注入 canonical 入口 ⇒ 不存在「未装配入口」的运行时状态。
        let interaction_gate = Arc::new(tokio::sync::Mutex::new(()));
        let interaction_router = Arc::new(
            super::super::interaction_router::SessionInteractionRouter::new(
                session_id.to_owned(),
                Arc::clone(&interaction_gate),
            ),
        );
        let session_invocation = if mcp_enabled {
            let pool = cfg
                .mcp_pool
                .as_ref()
                .and_then(|port| {
                    Arc::clone(port)
                        .downcast_arc::<peri_middlewares::mcp::McpClientPool>()
                        .ok()
                })
                .ok_or_else(|| {
                    AcpError::new(
                        -32603,
                        "session MCP pool missing; cannot assemble the canonical invocation entry",
                    )
                })?;
            // 取消父 = **session 生命周期**令牌（不是装配哨兵 `activation`）：
            // 既作为规则链 `AssemblyContext.cancel`，也作为 service 的 `session_cancel`
            // （`InvocationCancel::issue` 由它签发子令牌）。
            let cancel = session_lifetime.clone();
            let rules = super::super::workspace_interaction::build_idle_invocation_rules(
                &peri_middlewares::assembly::ProductionChainAssembler,
                &cfg,
                &configuration.provider,
                &configuration.config,
                session_id,
                &cwd,
                Arc::clone(&interaction_router)
                    as Arc<dyn peri_acp_types::interaction::UserInteractionBroker>,
                cancel.clone(),
                &disabled_middlewares,
                &host.session_resources,
                &task_manager, // 会话级管理器（同一实例）：idle 期异步 hook 须挂会话作用域
            )
            .map_err(|error| AcpError::new(-32603, error.to_string()))?;
            Some(Arc::new(
                peri_middlewares::mcp::session_invocation::SessionInvocationService::new(
                    peri_middlewares::mcp::session_invocation::SessionInvocationInputs {
                        pool: Arc::clone(&pool),
                        agent_id: peri_acp_types::identity::AgentId::new(),
                        session_id: session_id.to_owned(),
                        cwd: Arc::from(cwd.as_str()),
                        // hook 输出端口：idle 规则链的 hook 注入只走会话队列（与 turn 路径
                        // 同一队列实例，见 `SessionAccessPort::v2_message_queue`）。
                        queue: {
                            use peri_acp_types::session::SessionAccessPort as _;
                            let manager = host.session_manager.clone();
                            let sid = session_id.to_owned();
                            Arc::new(move || {
                                manager.v2_message_queue(&sid).unwrap_or_else(|| {
                                    // 与 `build_stage_context` 同一投影语义（取不到会话队列
                                    // 时用 detached 队列；生产路径上会话必然已登记）。
                                    tracing::debug!(
                                        session_id = %sid,
                                        "idle invocation queue lookup missed; using a detached queue"
                                    );
                                    peri_acp_types::session::MessageQueue::new()
                                })
                            })
                        },
                        rules: Arc::new(rules),
                        closed_instances: peri_middlewares::assembly::builtin_closed_instances(
                            &disabled_middlewares,
                        ),
                        interaction_broker: Some(Arc::clone(&interaction_router)
                            as Arc<dyn peri_acp_types::interaction::UserInteractionBroker>),
                        session_cancel: cancel,
                    },
                ),
            ))
        } else {
            None
        };
        // App 面 relay：canonical 入口在构造期注入（`PoolMcpAppsRelay::new` 必填），
        // 未装配入口的运行时状态不存在。仅 apps 能力开启时构造（其余情况 App 面
        // 本就不可达，relay 为 None 即显式拒绝）。
        if let Some(session_invocation) = session_invocation
            .as_ref()
            .filter(|_| source.mcp_profile.apps_enabled())
        {
            let pool = cfg
                .mcp_pool
                .as_ref()
                .and_then(|port| {
                    Arc::clone(port)
                        .downcast_arc::<peri_middlewares::mcp::McpClientPool>()
                        .ok()
                })
                .ok_or_else(|| {
                    AcpError::new(
                        -32603,
                        "session MCP pool missing; cannot assemble the MCP Apps relay",
                    )
                })?;
            let runtime_epoch = session_invocation.runtime_epoch();
            let invocation_port: Arc<dyn peri_acp_types::mcp_apps::SessionInvocationPort> =
                Arc::clone(session_invocation)
                    as Arc<dyn peri_acp_types::mcp_apps::SessionInvocationPort>;
            let apps_relay = peri_middlewares::mcp::apps_relay::PoolMcpAppsRelay::new(
                pool,
                runtime_epoch,
                Arc::clone(&invocation_port),
            );
            // 会话运行时世代登记：签发点（MCP bridge）据此给 App record 盖章，
            // 未登记即**不签发**。登记与会话环境同寿命（`close_session` 清除），
            // 登记点就是本装配点（与 relay 同一作用域、同一 epoch）。
            apps_relay.register_session_incarnation(session_id);
            let relay: Arc<dyn peri_acp_types::mcp_apps::McpAppsRelayPort> = Arc::new(apps_relay);
            // facade 与 relay **同点同源**：同一 router、同一 canonical 入口、同一
            // runtime epoch（纪元不同源会让 record 与 router 的纪元不一致，审批路由
            // 随即不匹配）；序号权威在 facade 的 ledger，relay 不再持任何序号计数器。
            cfg.mcp_apps_facade =
                Some(Arc::new(super::super::apps_facade::SessionAppsFacade::new(
                    session_id.to_owned(),
                    runtime_epoch,
                    Arc::clone(&interaction_router),
                    Arc::clone(&relay),
                    invocation_port,
                    cfg.host_task_spawner.clone(),
                    host.session_authorization.clone(),
                )));
            cfg.mcp_apps_relay = Some(relay);
        }
        Ok(Some(Arc::new(Self {
            cfg,
            activation,
            session_lifetime,
            interaction_gate,
            interaction_router,
            session_invocation,
            task_owner: tokio::sync::Mutex::new(task_owner),
            mcp_owner: tokio::sync::Mutex::new(mcp_owner),
            session_id: session_id.to_owned(),
            mcp_control_enabled: !source.bare && mcp_enabled,
            local_workspace_enabled,
            skills_face_closed,
            cwd,
            end_hooks: tokio::sync::Mutex::new(SessionEndState::Pending),
            cleanup_tasks: Arc::new(peri_agent::agent::async_tasks::TaskManager::new()),
            task_manager,
            #[cfg(test)]
            builtin_closed: closed_for_test,
            board_input,
            board_window: host.session_manager.board_window().clone(),
            board_wake: parking_lot::Mutex::new(None),
            board_consumer: parking_lot::Mutex::new(None),
            workflow_input: Some(workflow_input),
            workflow_consumer: parking_lot::Mutex::new(None),
            workflow_projection: parking_lot::Mutex::new(None),
        })))
    }

    pub(crate) fn activate(&self) {
        self.activation.cancel();
    }

    pub(crate) async fn await_vault_workspace(&self, root_id: &str) -> std::io::Result<()> {
        let unavailable = || std::io::Error::other("Vault workspace is not available");
        self.cfg
            .vault_workspace
            .as_ref()
            .filter(|binding| binding.root_id == root_id)
            .ok_or_else(unavailable)?;
        let pool = self
            .cfg
            .mcp_pool
            .as_ref()
            .and_then(|port| {
                Arc::clone(port)
                    .downcast_arc::<peri_middlewares::mcp::McpClientPool>()
                    .ok()
            })
            .ok_or_else(unavailable)?;
        pool.await_vault_workspace(&self.session_lifetime).await
    }

    /// session-owned 交互门（`SessionState.interaction_gate` 借用同一 `Arc`）。
    pub(crate) fn interaction_gate(&self) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(&self.interaction_gate)
    }

    /// session-owned 交互路由（prompt / App / Host 三个入口共用）。
    pub(crate) fn interaction_router(
        &self,
    ) -> &Arc<super::super::interaction_router::SessionInteractionRouter> {
        &self.interaction_router
    }

    /// session-level MCP Apps facade（`apps/*` 的唯一入口；apps 能力关闭时为 `None`）。
    pub(crate) fn apps_facade(&self) -> Option<&Arc<super::super::apps_facade::SessionAppsFacade>> {
        self.cfg.mcp_apps_facade.as_ref()
    }

    /// 冻结前读取 MetaHarness 覆盖文档（J6/X7/X8）：只经**本会话环境**的真实
    /// builtin `workspace` 实例，等其连接收口后一次性读启用 section。
    ///
    /// - 无池 / 无句柄且池初始化已收口（ready/failed）/ 句柄非 Connected ⇒ 空批，
    ///   由宿主按 X8「覆盖不可得 ⇒ 保持内置」处理（不回落磁盘）；
    /// - 等待上界 10s：builtin 实例是同进程链路，握手很快；失败会以 Failed 句柄出现
    ///   而立即短路，这里的上界只兜底「句柄始终不出现」的异常装配。
    pub(crate) async fn read_meta_docs(
        &self,
        enabled_sections: &std::collections::HashSet<String>,
    ) -> Result<std::collections::HashMap<String, String>, AcpError> {
        let Some(pool) = self.connected_workspace_pool().await else {
            return Ok(Default::default());
        };
        pool.read_builtin_workspace_meta(enabled_sections)
            .await
            .map_err(|error| AcpError::new(-32603, error))
    }

    /// Cold resume and fork reuse frozen content. They still need a live local
    /// workspace before publication, even when no workflow consumer is started.
    /// Leave remote workspaces on their own discovery and lazy activation paths.
    pub(crate) async fn activate_restored(&self) {
        self.activate();
        if self.local_workspace_enabled {
            let _ = self.connected_workspace_pool().await;
        }
    }

    /// Wait only for workspace registration. Stop as soon as the system set is
    /// settled, even when unrelated optional servers are still connecting.
    async fn connected_workspace_pool(&self) -> Option<&dyn peri_acp_types::ports::McpPoolPort> {
        let pool = self.cfg.mcp_pool.as_deref()?;
        let deadline = peri_time::monotonic_now() + std::time::Duration::from_secs(10);
        loop {
            match pool.builtin_workspace_state() {
                McpBuiltinWorkspaceState::Connected => return Some(pool),
                McpBuiltinWorkspaceState::Unavailable | McpBuiltinWorkspaceState::NotConnected => {
                    return None
                }
                McpBuiltinWorkspaceState::Absent => {}
            }
            if pool.snapshot()["systemPhase"]
                .as_str()
                .is_some_and(|phase| phase != "pending")
                || peri_time::monotonic_now() >= deadline
            {
                return None;
            }
            peri_time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// ACP 会话任务管理器；不承担 Workspace Bash 的所有权。
    pub(crate) fn task_manager(&self) -> Arc<dyn peri_acp_types::tasks::TaskManager> {
        Arc::clone(&self.task_manager)
    }

    /// 本环境装配时派生的 A24 关闭集（订阅建立门的唯一输入）。
    ///
    /// `cfg(test)`：这是**测试观察面**——验证关闭集来自哪份 frozen（而不是当轮配置）。
    #[cfg(test)]
    pub(crate) fn builtin_closed(&self) -> &std::collections::BTreeSet<String> {
        &self.builtin_closed
    }

    /// `cfg(test)`：测试观察面——bootstrap 装配是否向内置 Board 注入根。
    #[cfg(test)]
    pub(crate) fn board_input(&self) -> Option<&peri_mcp_board::BoardInstanceInput> {
        self.board_input.as_ref()
    }

    /// `cfg(test)`：canonical idle 执行的取消父（service **实际持有**的那根令牌）
    /// 是否已取消。
    ///
    /// 装配期必须为 `false`（否则 App 回调 / Host invoke 在审批前即被 `biased`
    /// select 判中断，生产装配下全不可用），[`Self::shutdown`] 之后必须为 `true`。
    /// `None` = 本环境未构造该入口（装配失败前不可达）。
    #[cfg(test)]
    pub(crate) fn session_invocation_cancelled(&self) -> Option<bool> {
        self.session_invocation
            .as_ref()
            .map(|service| service.session_cancelled())
    }

    /// workflow 脚本工具通道的宿主实现（issue #407）。
    ///
    /// `None` = 本环境没有 canonical 调用入口（无 MCP 装配）：consumer 侧以
    /// `tool_unavailable` 收敛，不伪造成功。
    pub(crate) fn workflow_tool_invoker(
        &self,
    ) -> Option<Arc<dyn peri_acp_types::workflow::WorkflowToolInvoker>> {
        self.session_invocation.as_ref().map(|service| {
            Arc::clone(service) as Arc<dyn peri_acp_types::workflow::WorkflowToolInvoker>
        })
    }

    pub(crate) async fn shutdown(&self) -> bool {
        #[cfg(test)]
        SHUTDOWN_OBSERVATIONS
            .get_or_init(|| std::sync::Mutex::new(Vec::new()))
            .lock()
            .unwrap()
            .push(self.session_id.clone());
        // 会话终结的**取消权威**：canonical idle 执行的取消父在此取消，在飞的
        // App 回调 / Host invoke 有界收尾（幂等；`session/close` 与失败路径排空
        // 都经此处）。放在排空之前：后续步骤不再接受新执行。
        self.session_lifetime.cancel();
        // Apps 域：销毁本层持有的 Host 操作域（已销毁的 namespace 不得重建；
        // 附件 namespace 随环境丢弃）。**不**取消已 dispatch 的调用。
        if let Some(facade) = self.cfg.mcp_apps_facade.as_ref() {
            facade.on_session_closing();
        }
        // 会话终结即撤销本会话声明的 MCP-over-ACP 路由与池条目：声明只在该
        // 会话存续期间有效，会话不再存活后既没有归属也不会有入站消息；处置必须
        // 在池关闭之前完成，否则 close_session 已无出站通道可用。实现幂等，
        // 关闭重试重复调用是安全的。
        if let Some(port) = self.cfg.acp_mcp.as_ref() {
            port.close_session(&self.session_id).await;
        }
        // Stop taking Board work before closing other projections, even if one of them
        // needs another shutdown attempt. The MCP pool must still accept lease releases.
        self.stop_board_consumer().await;
        // 终态 hook 的收尾结果不参与关闭成败：hook 是尽力而为的会话通知，
        // 完成/失败/证据未结算都不得阻止本次资源排空（Windows 上进程启动与
        // job 结算都可能超过等待窗口）。仅在 hook 仍在飞时要求客户端重试。
        let end_hooks = self.finish_session_end().await;
        // 关闭顺序第 ① 步（design §5.5 / §4.4）：密封运行时准入（不再接受新 run 与
        // 新任务发布；F6 `CloseGate` 的宿主接线点），随后停止消费者——停止领取新任务、
        // 取消在飞执行并有界等待收口（②③）；订阅随消费者句柄 drop 注销，均先于
        // 池关闭与订阅释放（④⑤由下方 task_owner / pool 关闭承担）。
        {
            let projection = self
                .workflow_projection
                .lock()
                .as_ref()
                .map(|projection| projection.client.clone());
            if let Some(projection) = projection {
                if let Err(error) = projection.close().await {
                    tracing::error!(%error, "workflow MCP shutdown has not been confirmed");
                    return false;
                }
            }
            self.stop_workflow_consumer().await;
            self.workflow_projection.lock().take();
        }
        let mut tasks = self.task_owner.lock().await;
        tasks.begin_shutdown();
        if let Some(pool) = self.cfg.mcp_pool.as_ref() {
            pool.begin_shutdown();
        }
        let host = tasks.shutdown().await;
        let mut mcp_tasks = self.mcp_owner.lock().await;
        mcp_tasks.begin_shutdown();
        let _ = mcp_tasks.shutdown().await;
        let pool = match self.cfg.mcp_pool.as_ref() {
            Some(pool) => pool.shutdown().await,
            None => peri_acp_types::ports::McpPoolShutdownReport::Complete {
                settled_services: 0,
                failed_services: 0,
            },
        };
        end_hooks
            && matches!(
                task_scope::HostTerminalShutdownReport::aggregate(host, pool, 0),
                task_scope::HostTerminalShutdownReport::Complete { .. }
            )
    }

    /// Keep one terminal hook execution across close retries. Its cleanup scope is
    /// separate because ordinary session task admission has already closed.
    pub(super) async fn finish_session_end(&self) -> bool {
        let mut state = self.end_hooks.lock().await;
        if matches!(*state, SessionEndState::Pending) {
            let hooks = self
                .cfg
                .hook_groups
                .iter()
                .flatten()
                .filter(|hook| hook.event == peri_acp_types::hooks::HookEvent::SessionEnd)
                .cloned()
                .collect::<Vec<_>>();
            if !self.activation.is_cancelled() || hooks.is_empty() {
                *state = SessionEndState::Finished;
            } else if let Err(error) =
                validate_expected(&self.cfg, &self.session_id, Some(&self.cwd)).await
            {
                // This hook never started. Invalid execution context must not
                // prevent draining resources that the session already owns.
                tracing::warn!(error = %error.message, "SessionEnd skipped: workspace binding is no longer valid");
                *state = SessionEndState::Skipped;
            } else {
                let cwd = self.cwd.clone();
                let session_id = self.session_id.clone();
                let model = self.cfg.provider.read().model_name().to_owned();
                let tasks = self.cleanup_tasks.clone();
                match self
                    .cleanup_tasks
                    .spawn_owned(assemble::build_session_end_task(
                        hooks, cwd, session_id, model, tasks,
                    )) {
                    Ok(handle) => *state = SessionEndState::Running(handle),
                    Err(error) => {
                        tracing::warn!(%error, "SessionEnd hook admission failed");
                        *state = SessionEndState::Failed;
                    }
                }
            }
        }
        if let SessionEndState::Running(handle) = &mut *state {
            // Timeout leaves the task and its process ownership in this environment;
            // the next close/EOF attempt joins the same invocation.
            match peri_time::timeout(std::time::Duration::from_secs(5), handle).await {
                Ok(Ok(())) => *state = SessionEndState::Finished,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "SessionEnd hook task failed");
                    *state = SessionEndState::Failed;
                }
                // Still in flight: this close cannot claim the hook settled, but the
                // resource drain must proceed; the client retries to join the same task.
                Err(_) => return false,
            }
        }
        // The hook scope only owns hook processes. Its evidence is advisory: a hook
        // that exited but whose job accounting has not settled (observed on Windows)
        // must not keep the session un-closeable forever.
        if self.cleanup_tasks.shutdown().await
            != peri_acp_types::tasks::TaskShutdownReport::Complete
        {
            tracing::warn!("SessionEnd hook cleanup did not settle");
        }
        true
    }
}

/// 门面行为失败 → ACP 错误：本机 workspace 语义保留领域分类，
/// 其余按行为失败上报，不把失败伪装成 workspace 问题。
pub(crate) fn resource_error(error: SessionResourceError) -> AcpError {
    match error.workspace_error() {
        Some(workspace) => super::workspace_error(workspace.clone()),
        None => AcpError::new(-32010, error.to_string()),
    }
}

/// 绑定复核强度。
///
/// 文件对象身份与 Git 布局不参与执行准入，因此准入边界（协议读请求、
/// `session/new` | `load` | `resume` | `fork` 的入口）与准入内的后续检查执行同一套
/// 判定：归属关系与 cwd 可用性。保留枚举只为调用方语义与 API 稳定，两者都不再重跑
/// Git 发现，也不再比较发现快照。
#[derive(Clone, Copy)]
pub(crate) enum BindingCheck {
    Full,
    Recorded,
}

/// 一次准入的权威检查：复核归属关系与 cwd 可用性。
///
/// `expected` 参数保留给调用方兼容，当前不参与判定（`check_expected` 忽略它）。
/// 一次准入只应调用一次（准入以本次复核为判定依据）；准入内的后续检查用
/// [`reassert_expected`]。
pub(crate) async fn validate_expected(
    cfg: &AcpServerConfig,
    session_id: &str,
    expected: Option<&str>,
) -> Result<ResolvedWorkspace, AcpError> {
    check_expected(cfg, session_id, expected, BindingCheck::Full).await
}

/// 同一次准入内的检查：与权威检查同一套判定，不启动外部进程。
///
/// 绑定不存在、归属关系不一致或 cwd 不可用时仍然失败；目录被替换、Git 布局变化
/// 不再影响准入。
pub(crate) async fn reassert_expected(
    cfg: &AcpServerConfig,
    session_id: &str,
    expected: Option<&str>,
) -> Result<ResolvedWorkspace, AcpError> {
    check_expected(cfg, session_id, expected, BindingCheck::Recorded).await
}

/// 按会话 identity 复核绑定（门面投影，只读、不改绑、不取执行权）。
pub(super) async fn check_expected(
    cfg: &AcpServerConfig,
    session_id: &str,
    _expected: Option<&str>,
    check: BindingCheck,
) -> Result<ResolvedWorkspace, AcpError> {
    let id = ThreadId::from(session_id.to_owned());
    let recheck = match check {
        BindingCheck::Full => BindingRecheck::Full,
        BindingCheck::Recorded => BindingRecheck::Recorded,
    };
    let workspace = cfg
        .controller
        .sessions()
        .validate_bound_workspace(&id, recheck)
        .await
        .map_err(resource_error)?;
    Ok(workspace)
}
