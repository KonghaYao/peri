//! Implementation of the APIs re-exported by the parent module.

use super::config_update;
use super::dispatch;
use super::info;
use super::notify;
use super::restore;
use super::session_mcp_setup;
use super::warn;
use super::AcpError;
use super::AcpServerConfig;
use super::Arc;
use super::CancelPolicy;
use super::CloseSessionResponse;
use super::DeleteSessionResponse;
use super::ForkSessionResponse;
use super::FrozenSnapshotBytes;
use super::FrozenState;
use super::HashMap;
use super::ListSessionsResponse;
use super::NewSessionDraft;
use super::NewSessionMeta;
use super::NewSessionResponse;
use super::ResolvedWorkspace;
use super::SessionBinding;
use super::SessionId;
use super::SessionInitialization;
use super::SessionState;
use super::Value;

/// fork source 读取/保存失败 → ACP 错误。
///
/// 门面失败保留领域分类（含访问权限与未决持久化状态）；领域与 IO 失败按
/// workspace 语义上报，不把门面错误降级成「存储不可用」。
pub(super) fn fork_source_error(error: anyhow::Error) -> AcpError {
    match error.downcast::<peri_acp_types::session_resources::SessionResourceError>() {
        Ok(error) => super::super::super::workspace::resource_error(error),
        Err(error) => super::super::super::workspace::workspace_error(error),
    }
}

pub(in super::super) fn enabled_meta_sections(
    config: &crate::provider::PeriConfig,
) -> std::collections::HashSet<String> {
    config
        .config
        .meta_harness
        .as_ref()
        .map(|entries| {
            entries
                .iter()
                .filter(|(section, enabled)| {
                    **enabled
                        && peri_acp_types::meta_harness::SECTION_IDS.contains(&section.as_str())
                })
                .map(|(section, _)| section.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// `session/new` 的根会话 ID 预留解析（wire：`_meta["peri.rootSessionId"]`）。
///
/// 语义是**建议值**，不是幂等写：合法且未被占用的 ID 只作为本次创建的草稿身份
/// （P1），既有会话不被覆盖（重复 ID 由发布段拒绝，见
/// [`ensure_reserved_session_id_available`]）。校验只在这里做一次：
///
/// - 部署级 opt-in 关闭（TUI / print / stdio 默认）⇒ 该键一律拒绝，**不**静默忽略
///   ——能力关闭必须真正不可达且失败可见。
/// - 非字符串 / 空串 / 非 UUID / 非 v7 一律 `-32602`；返回规范化（小写连字符）形式。
pub(crate) fn parse_reserved_root_session_id(
    params: &Value,
    enabled: bool,
) -> Result<Option<String>, AcpError> {
    let Some(value) = params
        .get("_meta")
        .and_then(|meta| meta.get("peri.rootSessionId"))
    else {
        return Ok(None);
    };
    if !enabled {
        return Err(AcpError::new(
            -32602,
            "peri.rootSessionId is not enabled for this host",
        ));
    }
    let Some(raw) = value.as_str() else {
        return Err(AcpError::new(-32602, "peri.rootSessionId must be a string"));
    };
    let Ok(id) = uuid::Uuid::parse_str(raw) else {
        return Err(AcpError::new(-32602, "peri.rootSessionId must be a UUIDv7"));
    };
    // v7 是宿主自身的身份口径（与会话数据同寿）：允许 v4 会让「同一身份」在不同
    // 客户端之间不可比较，也让时间序索引失去意义。
    if id.get_version_num() != 7 {
        return Err(AcpError::new(-32602, "peri.rootSessionId must be a UUIDv7"));
    }
    Ok(Some(id.to_string()))
}

/// 预留 ID 与既有身份冲突：`-32010`，不覆盖、不改名、不删除既有会话。
fn reserved_session_id_taken() -> AcpError {
    AcpError::new(-32010, "Session id already exists")
}

/// 预留 ID 的可用性核对：live 会话与持久会话都占住该身份。
///
/// 顺序固定为先 live、后持久：live 命中不需要读存储。持久侧用单列
/// `load_frozen_state`（缺失 = `NotFound`），不把整份历史读进内存。
///
/// 两次核对之后仍存在插入竞争窗口：`begin_initialization` 的主键约束是最终判据，
/// 失败时按既有存储分类上报（`-32010`），这里不伪造「确定未创建」。
async fn ensure_reserved_session_id_available(
    cfg: &AcpServerConfig,
    sessions: &HashMap<String, SessionState>,
    session_id: &str,
) -> Result<(), AcpError> {
    if sessions.contains_key(session_id) {
        return Err(reserved_session_id_taken());
    }
    match cfg
        .session_resources
        .load_frozen_state(&session_id.to_owned())
        .await
    {
        Ok(_) => Err(reserved_session_id_taken()),
        Err(error)
            if matches!(
                error.kind(),
                peri_acp_types::session_resources::SessionResourceErrorKind::NotFound
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(super::super::super::workspace::resource_error(error)),
    }
}

pub(crate) async fn handle_new(
    params: &Value,
    cfg: &AcpServerConfig,
    sessions: &mut HashMap<String, SessionState>,
) -> Result<Value, AcpError> {
    let agent_instructions = match params
        .get("_meta")
        .and_then(|meta| meta.get("peri.instructions"))
    {
        None => None,
        Some(Value::String(value)) if value.len() <= 64 * 1024 => {
            if value.contains(peri_agent::agent::model_bridge::SYSTEM_PROMPT_DYNAMIC_BOUNDARY) {
                return Err(AcpError::new(
                    -32602,
                    "peri.instructions contains reserved cache boundary",
                ));
            }
            (!value.is_empty()).then(|| value.clone())
        }
        Some(Value::String(_)) => {
            return Err(AcpError::new(-32602, "peri.instructions exceeds 64 KiB"));
        }
        Some(_) => return Err(AcpError::new(-32602, "peri.instructions must be a string")),
    };
    // 预留 root session ID：解析/校验先于任何准备与写库，非法或未授权不做副作用。
    let reserved_session_id = parse_reserved_root_session_id(params, cfg.reserved_root_session_id)?;
    let requested = params.get("cwd").and_then(Value::as_str).unwrap_or(".");
    let workspace = cfg
        .session_resources
        .resolve_workspace(std::path::Path::new(requested))
        .await
        .map_err(super::super::super::workspace::resource_error)?;
    let cwd = workspace
        .cwd
        .to_str()
        .ok_or_else(|| AcpError::new(-32602, "Execution directory is not UTF-8"))?
        .to_owned();
    // 只读准备：定格配置/插件/frozen，不创建 thread、
    // 不启动 MCP/hooks，也不写任何会话数据或本机登记。new 路径只在这里准备
    // 一次，发布段消费同一个准备对象。
    let mut prepared =
        super::super::super::prepared::PreparedSessionInputs::prepare_new_deferred(cfg, &cwd)?;
    prepared.workspace_root = Some(workspace.root.clone());
    prepared.agent_instructions = agent_instructions;
    prepared.session_mcp_servers = session_mcp_setup::session_mcp_servers(params)?;
    prepared.reserved_session_id = reserved_session_id;
    new_session_from_prepared(cfg, &workspace, prepared, sessions).await
}

/// `session/new` 的发布段：消费**已定格**的准备输入，一次写出 meta/binding/frozen
/// 随后复核准入、装配环境、发布 live 状态。
///
/// 本函数不读配置、不加载插件、不重建 frozen：保存字节与 live 状态都取自调用方
/// 给定的 `prepared`。测试以自己定格的准备对象直接驱动本函数，因此「保存字节 ==
/// 给定的 frozen 字节」是可断言的；准备之后外部输入若被改写，任何在这里重读或
/// 重建的实现都会产出不同字节而使断言失败。
pub(crate) async fn new_session_from_prepared(
    cfg: &AcpServerConfig,
    workspace: &ResolvedWorkspace,
    mut prepared: super::super::super::prepared::PreparedSessionInputs,
    sessions: &mut HashMap<String, SessionState>,
) -> Result<Value, AcpError> {
    let resources = cfg.session_resources.clone();
    let cwd = prepared.cwd.clone();
    // ── P1：草稿（frozen 暂空）──
    // 身份一次生成；「未发布创建」的 frozen 由 P5 一次性提交，因此内容准入（本次的
    // 准备产物）与发布之间不存在「保存了半份」的中间态。数据已保存但准入失败
    // （saved_but_not_admitted）原样上报，不谎称「确定未创建」。
    //
    // 预留 ID（部署级 opt-in）在这里**一次消费**：它直接成为 P1 草稿身份，不存在
    // 「先建后改名」；同一 ID 的第二次创建在可用性核对处被拒绝（既有会话不被覆盖）。
    let reserved_session_id = prepared.reserved_session_id.take();
    let session_id = reserved_session_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::now_v7().to_string());
    if let Some(reserved) = reserved_session_id.as_deref() {
        ensure_reserved_session_id_available(cfg, sessions, reserved).await?;
    }
    let initialization = resources
        .begin_initialization(&NewSessionDraft {
            thread_id: session_id.clone(),
            created_at: peri_time::now_utc_rfc3339(),
            meta: NewSessionMeta {
                title: None,
                cwd: cwd.clone(),
                parent_thread_id: None,
                hidden: false,
                cancel_policy: CancelPolicy::default(),
                snapshot_at_message_id: None,
            },
            binding: SessionBinding::from_workspace(workspace),
        })
        .await
        .map_err(super::super::super::workspace::resource_error)?;
    let thread_id = session_id.clone();
    // 创建后的同一次准入复核：与草稿事务写入的绑定比对已记录证据。
    if let Err(error) = resources.validate_session(&session_id, workspace).await {
        let error = super::super::super::workspace::resource_error(error);
        return Err(drain_and_abandon(None, &initialization, error).await);
    }
    let identity = match restore::response_identity(cfg, &session_id).await {
        Ok(identity) => identity,
        Err(error) => return Err(drain_and_abandon(None, &initialization, error).await),
    };
    // ── P2：装配（MCP pool 挂起；frozen 消费准备产物，不重建）──
    // 装配失败时环境尚未建立（没有对外资源需要排空），撤销未发布的创建即可。
    let environment =
        match super::super::super::workspace::SessionEnvironment::assemble_prepared_without_frozen(
            cfg,
            &prepared,
            &session_id,
        )
        .await
        {
            Ok(environment) => environment,
            Err(error) => {
                return Err(drain_and_abandon(None, &initialization, error).await);
            }
        };
    // ── P3：activate（资源准入开始）──
    // B3 口径写死为「P0–P5 发布前」：发布点（P6 的 `sessions.insert`）之前可以发生
    // 准备、装配、activate 与资源读取，**不含**工具执行、模型请求与 hook；此处提前
    // activate 后会话仍不在 `sessions` 表里，尚不可提交执行。
    if let Some(environment) = &environment {
        environment.activate();
    }
    let cfg = environment.as_ref().map(|env| &env.cfg).unwrap_or(cfg);

    // ── P4：activate 后读取 builtin workspace resources（覆盖文档 + 技能快照），
    //    再构建 frozen ──
    // 读取/构建失败按发布前失败处理（X8 的覆盖不可得走降级；X5 的 system 技能面
    // 读取失败走 J2 补偿 fail-closed）：先排空本次已起的环境，再撤销未发布的创建
    // ——不进入 commit，也不留任何半提交。
    // 无启用 section 时不去等 workspace 连接（覆盖不可得即内置，X8；不扩大请求时延）。
    let enabled_sections = enabled_meta_sections(&prepared.configuration.config);
    let docs = match environment.as_ref() {
        Some(env) if !enabled_sections.is_empty() => {
            match env.read_meta_docs(&enabled_sections).await {
                Ok(docs) => docs,
                Err(error) => {
                    return Err(
                        drain_and_abandon(environment.as_ref(), &initialization, error).await,
                    );
                }
            }
        }
        _ => HashMap::new(),
    };
    // W4b（F3/J1）：按 skills 能力聚合本会话可见的 MCP 技能元数据快照——
    // 冻结 system prompt 的技能摘要由它渲染。SkillsMiddleware 关闭时为空；
    // host-assigned system workspace 读取失败 ⇒ fail-closed（下面按 J2 补偿后
    // 返回错误），其他声明 skills 的 server 失败只记录诊断并保留其余条目。
    let skill_catalog = match environment.as_ref() {
        Some(env) => match env.read_skill_catalog().await {
            Ok(catalog) => catalog,
            Err(error) => {
                return Err(drain_and_abandon(environment.as_ref(), &initialization, error).await);
            }
        },
        None => Vec::new(),
    };
    // W5（E15）：项目指令（AGENTS.md / CLAUDE.md / CLAUDE.local.md）同样在内容
    // 准入期从 system 来源读取——宿主本地读盘与 `@import` 解析已归 provider。
    let instructions = match environment.as_ref() {
        Some(env) => match env.read_workspace_instructions().await {
            Ok(instructions) => instructions,
            Err(error) => {
                return Err(drain_and_abandon(environment.as_ref(), &initialization, error).await);
            }
        },
        None => Default::default(),
    };
    if let Err(error) =
        prepared.build_frozen_after_activation(cfg, docs, &skill_catalog, &instructions)
    {
        return Err(drain_and_abandon(environment.as_ref(), &initialization, error).await);
    }
    let frozen_data = prepared
        .frozen
        .clone()
        .ok_or_else(|| AcpError::new(-32603, "Frozen snapshot was not built"))?;
    let frozen_encoded = prepared
        .frozen_encoded
        .clone()
        .ok_or_else(|| AcpError::new(-32603, "Frozen snapshot bytes were not built"))?;
    // ── P5：commit_frozen（一次性 CAS）──

    // 失败时按效果结清纪律处理：先重读单条判据，只有确证未生效才撤销；判据不可得
    // 时保留草稿及未决持久化事实，绝不删除。
    let frozen_bytes = FrozenSnapshotBytes::new(frozen_encoded);
    if let Err(error) = initialization.commit_frozen(&frozen_bytes).await {
        match committed_frozen_state(&resources, &session_id).await {
            Ok(true) => {
                warn!(
                    session_id = %session_id,
                    "frozen commit reported an error but the snapshot is present; publishing"
                );
            }
            Ok(false) => {
                let error = super::super::super::workspace::resource_error(error);
                return Err(drain_and_abandon(environment.as_ref(), &initialization, error).await);
            }
            Err(criterion) => {
                // 判据不可得：不得删除。环境仍按「未发布」排空（尽力），草稿连同
                // 未结清的执行代际留给显式恢复。
                let error = AcpError::new(
                    -32603,
                    format!(
                        "frozen commit failed and its outcome cannot be proven ({}); \
                         the unpublished session was kept for explicit recovery",
                        criterion.message
                    ),
                );
                let _ =
                    drain_environment_preserving(environment.as_ref(), &session_id, &error).await;
                return Err(error);
            }
        }
    }

    // ── P6 之前的同一任务内登记（非对外可见点）──
    // 通过 SessionManager 统一构造路径，并登记 AcpSession 记录以支撑
    // cascade cancel 子 agent 与 goal_state（见 SessionManager::ensure_session）。
    // frozen 与准备阶段同源：内容与字节都来自同一 PreparedSessionInputs
    // （日期/运行环境/配置/插件 roots 均为准备阶段定格的那一份），不二次构建；
    // 保存字节已由 P5 的 commit 一次写出，因此这里不存在「发布后需补偿」的中间态。
    cfg.session_manager.ensure_session_with_task_manager(
        &session_id,
        &cwd,
        environment.as_ref().map(|env| env.task_manager()),
    );

    if let Err(error) = crate::host::workspace::attach_consumers(
        cfg,
        &session_id,
        environment.as_ref(),
        &frozen_data,
    )
    .await
    {
        // P5 已提交 frozen：只排空环境，不再调用必返回 typed Conflict 的撤销；
        // 清理失败不覆盖原始错误，已提交草稿原样保留。
        let _ = drain_environment_preserving(environment.as_ref(), &session_id, &error).await;
        return Err(error);
    }

    // ── P6：发布（`sessions.insert` 是唯一对外可见点）──
    // 发布之后才可能有 prompt/执行；activate 已在 P3
    // 完成，因此这里的两次动作之间没有 await，不存在「已可见但资源未起」的窗口。
    sessions.insert(
        session_id.clone(),
        SessionState {
            session_id: session_id.clone(),
            thread_id: thread_id.clone(),
            cwd: cwd.clone(),
            environment: environment.clone(),
            closing: false,
            close_in_flight: 0,
            context_ownership: crate::host::ContextOwnership::Resident,
            history_payloads: Vec::new(),
            structure_version: 0,
            session_generation: crate::host::next_session_generation(),
            history_window: Default::default(),
            live_delivery: None,
            event_health: Default::default(),
            cancel_token: None,
            // session-owned 交互门：环境自带（router 借用同一 Arc，跨轮共享）。
            interaction_gate: super::super::super::workspace_interaction::session_interaction_gate(
                environment.as_deref(),
            ),
            host_request_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            continuation_armed: false,
            continuation_epoch: 0,
            continuation_in_flight: false,
            continuation_mq_steering_pending: false,
            recovery_settlement_pending: false,
            view_only: false,
            frozen: Some(frozen_data),
            recall_items: Vec::new(),
            agent_pool: crate::session::agent_pool::AgentPool::new(),
            title: None,
            tags: Vec::new(),
        },
    );

    info!(session_id = %session_id, "ACP session created with ThreadStore");
    let config_options = {
        let c = cfg.peri_config.read();
        let p = cfg.provider.read();
        config_update::make_config_options(&c, &p, cfg.permission_mode.load())
    };
    let resp = NewSessionResponse::new(SessionId::new(&*session_id)).config_options(config_options);
    // 将暂存的 peri caps 关联到新 session（MpscTransport 路径：若未
    // 显式调用 initialize（TUI 内部连接），默认全部 cap=true）。首次
    // AvailableCommandsUpdate 必须由 host 在 session/new response 成功发送后
    // 推送，确保客户端已能按 response 中的 sessionId 建立通知路由。
    cfg.session_manager.ensure_session_caps(&session_id);

    // BRIDGE_RESET_COUNTER handles stale committed cleanup; no explicit clear needed
    restore::identity_response(
        serde_json::to_value(resp).map_err(|e| AcpError::new(-32603, e.to_string()))?,
        identity,
    )
}

/// P5 失败后的效果结清：单条判据 `threads.frozen_context`。
///
/// `Ok(true)` = 非 NULL ⇒ 提交实际生效（转发布）；`Ok(false)` = NULL 且读得到
/// ⇒ 确证未提交（可撤销）；`Err` = 判据不可得 ⇒ 不得删除。
pub(super) async fn committed_frozen_state(
    resources: &Arc<dyn peri_acp_types::session_resources::SessionResources>,
    session_id: &str,
) -> Result<bool, AcpError> {
    // 判据只读 frozen：有效视图足够，不加载 own 正文。
    let snapshot = resources
        .load_active_snapshot(&session_id.to_owned())
        .await
        .map_err(super::super::super::workspace::resource_error)?;
    match snapshot.frozen {
        FrozenState::Present(_) => Ok(true),
        FrozenState::LegacyAbsent => Ok(false),
    }
}

/// 尽力排空环境（不撤销）：shutdown 未确认只记录，由调用方保留原始错误与草稿。
async fn drain_environment_preserving(
    environment: Option<&Arc<super::super::super::workspace::SessionEnvironment>>,
    session_id: &str,
    original_error: &AcpError,
) -> bool {
    let Some(environment) = environment else {
        return true;
    };
    if environment.shutdown().await {
        return true;
    }
    let cleanup = AcpError::new(
        -32603,
        "session resources did not confirm shutdown; the unpublished session was kept",
    );
    warn!(
        session_id = %session_id,
        original = %original_error,
        cleanup = %cleanup,
        "session publication cleanup failed; preserving the original error"
    );
    false
}

/// 发布前失败的补偿：环境先排空，**排空确认之后**才撤销未发布的创建。
///
/// 顺序不变量（§5.1）：`abandon` 必须在环境 drain 完成之后——否则资源持有的是已删除
/// 会话的资源句柄；排空未确认时不撤销（草稿与未决持久化保留）。
///
/// 清理失败一律不覆盖 `original_error`：保留原始错误码与消息，记录 session_id、
/// 原始错误与清理错误。撤销返回 typed Conflict（典型为已提交 frozen 草稿不可撤销）
/// 时仅记录并保留草稿，不删除。
pub(in super::super) async fn drain_and_abandon(
    environment: Option<&Arc<super::super::super::workspace::SessionEnvironment>>,
    initialization: &Arc<dyn SessionInitialization>,
    original_error: AcpError,
) -> AcpError {
    let session_id = initialization.thread_id().clone();
    if !drain_environment_preserving(environment, &session_id, &original_error).await {
        return original_error;
    }
    if let Err(cleanup) = initialization.clone().abandon().await {
        let conflict = matches!(
            cleanup.kind(),
            peri_acp_types::session_resources::SessionResourceErrorKind::Conflict { .. }
        );
        let cleanup_error = super::super::super::workspace::resource_error(cleanup);
        if conflict {
            warn!(
                session_id = %session_id,
                original = %original_error,
                cleanup = %cleanup_error,
                "unpublished session cleanup returned a conflict; keeping the draft and preserving the original error"
            );
        } else {
            warn!(
                session_id = %session_id,
                original = %original_error,
                cleanup = %cleanup_error,
                "unpublished session cleanup failed; preserving the original error"
            );
        }
    }
    original_error
}

/// fork 未发布目标的补偿：清理失败一律保留原始错误（含并发 live 冲突的 retry 错误）。
///
/// 环境存在时先确认 shutdown；未确认则保留目标行、不撤销。确认后经
/// `abandon_initialization` 删除目标行（fork 目标无「未提交 frozen」判据）。
pub(super) async fn abandon_fork_target_preserving(
    resources: &Arc<dyn peri_acp_types::session_resources::SessionResources>,
    thread_id: &str,
    environment: Option<&Arc<super::super::super::workspace::SessionEnvironment>>,
    original_error: AcpError,
) -> AcpError {
    if !drain_environment_preserving(environment, thread_id, &original_error).await {
        return original_error;
    }
    if let Err(cleanup) = resources
        .abandon_initialization(&thread_id.to_owned())
        .await
    {
        let cleanup_error = super::super::super::workspace::resource_error(cleanup);
        warn!(
            session_id = %thread_id,
            original = %original_error,
            cleanup = %cleanup_error,
            "unpublished fork target cleanup failed; preserving the original error"
        );
    }
    original_error
}

/// `session/new` response 成功写入 transport 后执行的初始化通知。///
/// commands 首发与 MCP 预热必须保持此顺序：先挂载命令注册表的 on_change
/// 回调并发送 snapshot，再启动 MCP 发现，避免发现结果抢在首次 snapshot 前推送。
pub(crate) async fn after_new_response(
    cfg: &AcpServerConfig,
    transport: &Arc<dyn crate::transport::AcpTransport>,
    session_id: &str,
) {
    let peri_caps = cfg.session_manager.ensure_session_caps(session_id);
    notify::send_available_commands_update(
        transport,
        session_id,
        &peri_caps,
        cfg.session_manager.command_registry_for(session_id),
        cfg.stdio_command_filter,
    )
    .await;
    // 会话建立后立即对齐 Coordinator 模式：beta 开启的会话默认激活，事件先于
    // 任何 turn；TUI 在会话边界复位后据此重新点亮 footer/标签。
    if let Some(mode) = cfg.session_manager.coordinator_mode_for(session_id) {
        notify::send_coordinator_mode_event(transport, session_id, &peri_caps, mode.is_active())
            .await;
    }
    prewarm_session_mcp_discovery(cfg, session_id);
}

// 曾有的「会话存储登记」两条 RPC（`peri/session_store_status` /
// `peri/session_register_store`）按用户裁决撤销：不再有本机登记、准入裁决与跨安装
// 来源判定，配置里指到哪个 store 就直接用哪个。历史见
// `docs/design/40-acp-protocol.md`。

pub(crate) async fn handle_list(params: &Value, cfg: &AcpServerConfig) -> Result<Value, AcpError> {
    if let Some(extension) = params
        .get("_meta")
        .and_then(|meta| meta.get("peri.sessionWorkspaceV1"))
    {
        if !cfg
            .session_manager
            .effective_host_caps()
            .session_workspace_v1
        {
            return Err(AcpError::new(
                -32602,
                "Session workspace capability was not negotiated",
            ));
        }
        let scope = serde_json::from_value(
            extension
                .get("scope")
                .cloned()
                .ok_or_else(|| AcpError::new(-32602, "missing scope"))?,
        )
        .map_err(|e| AcpError::new(-32602, format!("Invalid scope: {e}")))?;
        let cursor = extension
            .get("cursor")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|e| AcpError::new(-32602, format!("Invalid cursor: {e}")))?;
        let limit = extension
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(100)
            .clamp(1, 500) as u32;
        let query = peri_acp_types::workspace::ScopedThreadQuery {
            scope,
            cursor,
            limit,
        };
        let page = if extension.get("archived").and_then(Value::as_bool) == Some(true) {
            cfg.session_resources.list_archived_sessions(&query).await
        } else {
            cfg.session_resources.list_sessions(&query).await
        }
        .map_err(super::super::super::workspace::resource_error)?;
        let entries = page
            .entries
            .iter()
            .map(|entry| {
                agent_client_protocol_schema::v2::SessionInfo::new(
                    SessionId::new(entry.thread.id.clone()),
                    entry.effective_cwd.clone(),
                )
                .title(entry.thread.title.clone())
            })
            .collect::<Vec<_>>();
        let mut response = serde_json::to_value(ListSessionsResponse::new(entries))
            .map_err(super::super::super::workspace::workspace_error)?;
        response["_meta"]["peri.sessionWorkspaceV1"] =
            serde_json::json!({ "threads": page.entries, "nextCursor": page.next_cursor });
        return Ok(response);
    }
    let cwd_filter = params.get("cwd").and_then(|v| v.as_str());
    let entries = dispatch::list_sessions_as_info(cfg.controller.as_ref(), cwd_filter)
        .await
        .map_err(|e| AcpError::new(-32603, format!("Failed to list sessions: {e}")))?;

    let resp = ListSessionsResponse::new(entries);
    serde_json::to_value(resp).map_err(|e| AcpError::new(-32603, format!("Serialize failed: {e}")))
}

pub(crate) async fn handle_close(
    params: &Value,
    cfg: &AcpServerConfig,
    sessions: &mut HashMap<String, SessionState>,
) -> Result<Value, AcpError> {
    let id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?;
    super::close_session(cfg, sessions, id, false).await?;
    serde_json::to_value(CloseSessionResponse::new())
        .map_err(super::super::super::workspace::workspace_error)
}

pub(crate) async fn handle_delete(
    params: &Value,
    cfg: &AcpServerConfig,
    sessions: &mut HashMap<String, SessionState>,
) -> Result<Value, AcpError> {
    let id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?;
    super::close_session(cfg, sessions, id, true).await?;
    serde_json::to_value(DeleteSessionResponse::new())
        .map_err(super::super::super::workspace::workspace_error)
}

/// 进程内/测试入口；生产 `ServerLoop` 使用 [`restore::handle_fork_shared`]
/// （短锁准备 + 锁外 fork I/O）。
pub(crate) async fn handle_fork(
    params: &Value,
    cfg: &AcpServerConfig,
    sessions: &mut HashMap<String, SessionState>,
    transport: &Arc<dyn crate::transport::AcpTransport>,
) -> Result<Value, AcpError> {
    let source_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?;
    // prepare_existing 已在本准入里完整复核过源会话，这里只复核已记录证据。
    restore::prepare_existing(params, cfg, sessions).await?;
    let workspace = super::super::super::workspace::reassert_expected(
        cfg,
        source_id,
        params.get("cwd").and_then(Value::as_str),
    )
    .await?;
    let source = sessions
        .get(source_id)
        .ok_or_else(|| AcpError::new(-32602, "Load the source session before forking"))?;
    if source.cancel_token.is_some()
        || cfg
            .session_manager
            .get_session(source_id)
            .is_some_and(|s| !s.active_agents.is_empty() || !s.task_manager.is_execution_idle())
    {
        return Err(AcpError::new(
            -32010,
            "Cannot fork while source execution is active",
        ));
    }
    if source.frozen.is_none() {
        return Err(AcpError::new(-32603, "Source frozen snapshot is missing"));
    }
    let cwd_owned = workspace
        .cwd
        .to_str()
        .ok_or_else(|| AcpError::new(-32602, "Execution directory is not UTF-8"))?
        .to_owned();
    let cwd = cwd_owned.as_str();
    // 一致 source 快照：payload/flags/binding/frozen 一次读出，ID 重映射是领域纯函数，
    // 目标快照由门面一次保存（不逐条写 flags、不做存储补偿）。
    let fork_source = dispatch::load_fork_source(&cfg.session_resources, source_id)
        .await
        .map_err(fork_source_error)?;
    // 普通 fork 复用 source 已持久化的精确 frozen 字节（内存对象只是同一次保存的
    // 解码视图），不按当前日期/目录重冻。frozen 与本次保存同源：字节来自 source
    // 快照，装配消费 `prepared` 的解码视图，不二次构建。
    let mut prepared = super::super::super::prepared::PreparedSessionInputs::prepare_fork(
        cfg,
        cwd,
        fork_source.frozen.as_str(),
    )?;
    prepared.workspace_root = Some(workspace.root.clone());
    prepared.session_mcp_servers = session_mcp_setup::session_mcp_servers(params)?;
    let frozen_data = prepared
        .frozen
        .clone()
        .ok_or_else(|| AcpError::new(-32603, "Fork frozen snapshot is missing"))?;
    let (new_thread_id, published_payloads) = dispatch::fork_bound_session(
        &cfg.session_resources,
        &fork_source,
        &workspace,
        peri_time::now_utc_rfc3339(),
    )
    .await
    .map_err(fork_source_error)?;

    let identity = match restore::response_identity(cfg, &new_thread_id).await {
        Ok(identity) => identity,
        Err(error) => {
            // identity 装配失败：环境尚未建立，撤销本次未发布的创建即可。
            return Err(abandon_fork_target_preserving(
                &cfg.session_resources,
                &new_thread_id,
                None,
                error,
            )
            .await);
        }
    };
    let environment = match super::super::super::workspace::SessionEnvironment::assemble_prepared(
        cfg,
        &prepared,
        &new_thread_id,
    )
    .await
    {
        Ok(environment) => environment,
        Err(error) => {
            // 装配失败时环境尚未建立（没有对外资源需要排空）：撤销未发布的创建。
            return Err(abandon_fork_target_preserving(
                &cfg.session_resources,
                &new_thread_id,
                None,
                error,
            )
            .await);
        }
    };
    let cfg = environment.as_ref().map(|env| &env.cfg).unwrap_or(cfg);

    let new_session_id = new_thread_id.clone();
    cfg.session_manager.ensure_session_with_task_manager(
        &new_session_id,
        cwd,
        environment.as_ref().map(|env| env.task_manager()),
    );
    let caps = cfg.session_manager.ensure_session_caps(&new_session_id);
    if let Some(environment) = &environment {
        environment.activate_restored().await;
    }
    if let Err(error) = crate::host::workspace::attach_consumers(
        cfg,
        &new_session_id,
        environment.as_ref(),
        &frozen_data,
    )
    .await
    {
        return Err(abandon_fork_target_preserving(
            &cfg.session_resources,
            &new_thread_id,
            environment.as_ref(),
            error,
        )
        .await);
    }

    sessions.insert(
        new_session_id.clone(),
        SessionState {
            session_id: new_session_id.clone(),
            thread_id: new_thread_id.clone(),
            cwd: cwd.to_string(),
            environment: environment.clone(),
            closing: false,
            close_in_flight: 0,
            context_ownership: crate::host::ContextOwnership::Resident,
            history_payloads: published_payloads,
            structure_version: 0,
            session_generation: crate::host::next_session_generation(),
            history_window: Default::default(),
            live_delivery: None,
            event_health: Default::default(),
            cancel_token: None,
            // session-owned 交互门：环境自带（router 借用同一 Arc，跨轮共享）。
            interaction_gate: super::super::super::workspace_interaction::session_interaction_gate(
                environment.as_deref(),
            ),
            host_request_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            continuation_armed: false,
            continuation_epoch: 0,
            continuation_in_flight: false,
            continuation_mq_steering_pending: false,
            recovery_settlement_pending: false,
            view_only: false,
            frozen: Some(frozen_data),
            recall_items: Vec::new(),
            agent_pool: crate::session::agent_pool::AgentPool::new(),
            title: None,
            tags: Vec::new(),
        },
    );

    info!(source = %source_id, new = %new_session_id, "Session forked");
    // Push AvailableCommandsUpdate notification + 预热 MCP skill 发现
    // （决策 B 扩展，与 session/new 同构；stdio 装配面同款行为——fork 产生
    // 新 session 后无需等首 turn before_agent 装配即有 mcp 命令）。
    notify::send_available_commands_update(
        transport,
        &new_session_id,
        &caps,
        cfg.session_manager.command_registry_for(&new_session_id),
        cfg.stdio_command_filter,
    )
    .await;
    // 会话边界会清空 TUI 的 footer 开关；发布后立即对齐当前模式。
    if let Some(mode) = cfg.session_manager.coordinator_mode_for(&new_session_id) {
        notify::send_coordinator_mode_event(transport, &new_session_id, &caps, mode.is_active())
            .await;
    }
    prewarm_session_mcp_discovery(cfg, &new_session_id);
    let resp = ForkSessionResponse::new(SessionId::new(new_session_id.clone()));
    restore::identity_response(
        serde_json::to_value(resp).map_err(super::super::super::workspace::workspace_error)?,
        identity,
    )
}

/// 新会话 MCP skill 发现预热（决策 B 扩展）：session/new 完成时挂接连接
/// 事件 notifier + 触发幂等发现，chain 首 turn 装配前即可开始。任何组件
/// 缺失（pool 未装配 / registry 缺失）→ 空跑返回，由首 turn 装配兜底；
/// cancel 持 session token，会话关闭即早退。notifier 无 ExecutorEvent 通道
/// （通知展示由首 turn 装配覆盖为完整版），连接完成事件在此即触发发现。
pub(in super::super) fn prewarm_session_mcp_discovery(cfg: &AcpServerConfig, session_id: &str) {
    let Some(pool) = cfg.mcp_pool.clone() else {
        return;
    };
    let Some(registry) = cfg.session_manager.mcp_skill_registry_for(session_id) else {
        return;
    };
    let Some(command_registry) = cfg.session_manager.command_registry_for(session_id) else {
        return;
    };
    let Some(cancel) = cfg
        .session_manager
        .inner_sessions()
        .get(session_id)
        .map(|s| s.cancel_token.clone())
    else {
        return;
    };
    pool.clone()
        .attach_connection_notifier(Some(&registry), Some(&command_registry), &cancel);
    pool.prewarm_discovery(&registry, &command_registry, session_id, &cancel);
}

#[cfg(test)]
#[path = "session_lifecycle_dispatch_test.rs"]
mod reserved_root_session_tests;
