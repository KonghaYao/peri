use peri_acp_types::thread::ThreadId;
use std::borrow::Cow;
use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;

use peri_acp_types::command::CommandContext;
use peri_acp_types::command::CommandFeedback;
use peri_acp_types::command::CommandOutcome;
use peri_acp_types::command::CommandResult;
use peri_acp_types::command::FeedbackChannel;
use peri_acp_types::command::FeedbackLevel;
use peri_acp_types::command::PromptStopReason;
use peri_acp_types::command::ResolvedCommand;
use peri_acp_types::compact::CompactConfig;
use peri_acp_types::event::EventSink;
use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session::ExecutionFailure;
use peri_acp_types::session::PromptResult;
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::tasks::TaskManager;
use tokio_util::sync::CancellationToken;

use crate::session::transcript::{CompactionCommitState, MessageTranscript};

/// 命令注册表查找闭包（ACP 协议面注册表注入）。
///
/// P1-6 定案：返回 `Option<ResolvedCommand>` 全链统一——args 词法切分由
/// 注册表 `resolve` 唯一实现（设计不变式 3），拦截层消费 `resolved.args`
/// 与 `resolved.entry.args_schema`。
pub type CommandLookupFn = Arc<dyn Fn(&str) -> Option<ResolvedCommand> + Send + Sync>;

// ── Intercept Request parameter object ─────────────────────────────────────

/// 命令拦截请求（参数对象，避免 12 个位置参数）。
///
/// L5 依赖反转：`peri_config`（ACP provider 配置）不进入本结构——compact
/// 配置经 [`InterceptRequest::compact_config_loader`] 注入闭包按
/// `load_compact_config` 语义预填（env overrides 每轮重新应用）；
/// 命令注册表查找经 [`InterceptRequest::command_lookup`] 注入（ACP 协议面
/// 会话级注册表语义，`resolve` 严格精确）。
pub struct InterceptRequest<'request> {
    // ── 消息上下文 ──
    pub content: &'request MessageContent,
    /// Canonical effective history (reminders included). The `BaseMessage`
    /// projection is derived only after a command has been resolved, so ordinary
    /// prompts pay no full-history copy for command recognition.
    ///
    /// 生产调用点传 `Cow::Borrowed`（零拷贝）；测试夹具可传 `Cow::Owned`。
    pub history_payloads: Cow<'request, [peri_acp_types::store::PersistedPayload]>,
    // ── 会话上下文 ──
    pub cwd: &'request str,
    pub session_id: &'request str,
    pub cancel: &'request CancellationToken,
    pub session_resources: Option<Arc<dyn SessionResources>>,
    pub thread_id: Option<String>,
    /// 发起本轮 prompt 的 requestId（TUI 提交时生成）；命令 Done 回带它，
    /// TUI 才能精确关闭对应 loading。无 RPC 绑定（测试/非 prompt 路径）为 None。
    pub request_id: Option<&'request str>,
    // ── 冻结数据投影（原 FrozenSessionData；ACP 调用点投影字符串）──
    pub frozen_claude_md: Option<String>,
    pub frozen_claude_local_md: Option<String>,
    pub frozen_skill_summary: Option<String>,
    pub frozen_system_prompt: Option<String>,
    // ── 运行时服务 ──
    pub event_sink: &'request Arc<dyn EventSink>,
    pub auxiliary_model: &'request Option<Arc<dyn peri_model::Model>>,
    // ── 异步服务 ──
    pub task_manager: &'request Arc<dyn TaskManager>,
    /// 会话级 goal 控制面（手动 `/compact` 硬记忆的运行时来源）。
    pub goal_controller: Option<Arc<dyn peri_acp_types::goal::GoalController>>,
    pub mcp_pool: Option<Arc<dyn peri_acp_types::ports::McpPoolPort>>,
    pub frozen_refresh: Option<crate::session::exec::executor::FrozenRefresh>,
    /// 会话级后台结果处理责任；`/compact` 必须据此保护未覆盖的终态通知。
    pub async_result_mailbox: Option<Arc<crate::session::async_result_mailbox::AsyncResultMailbox>>,
    // ── 注入面（L5 依赖反转）──
    /// 命令注册表查找（ACP 协议面注册表；`None` = 未注册，fall-through）。
    pub command_lookup: CommandLookupFn,
    /// compact 配置装载（ACP 侧 `load_compact_config` 语义，含 env overrides）。
    pub compact_config_loader: Arc<dyn Fn() -> CompactConfig + Send + Sync>,
}

/// 编排层统一反馈出口（Phase 5 Step 1）：UiOnly/Session 均发射
/// `CommandFeedback` 事件；channel=Session 额外把 message 以系统消息追加进
/// `result.messages`（经持久化落 thread store，并由有效集合 / 持久化事实接续）。
///
/// 发射唯一归属本函数——命令只返回 `feedback` 字段，命令内零事件代码
/// （设计 §80/§89；P1-4）。调用时序：`handler.execute` 之后、`push_done`
/// 之前（R5：feedback 事件与 push_done 经同一 EventSink 顺序发送，TUI 无
/// id 配对依赖该顺序）。
///
/// # 暴露方式
/// `pub` + 经 `peri_agent::session::exec::executor_helpers` 模块路径可达
/// （模块链 pub，peri-acp 侧已有 use 先例：`host/prompt.rs` /
/// `host/executor_flow_test.rs`）；peri-acp 侧直接 `use`，无需 re-export 桥。
pub async fn emit_command_feedback(
    sink: &Arc<dyn EventSink>,
    session_id: &str,
    result: &mut CommandResult,
) {
    if let Some(fb) = result.feedback.take() {
        if let Err(error) = sink
            .push_event(
                session_id,
                &ExecutorEvent::CommandFeedback(CommandFeedback {
                    level: fb.level,
                    message: fb.message.clone(),
                    channel: fb.channel,
                }),
                0,
            )
            .await
        {
            tracing::warn!(session_id, error = %error, "command feedback event send failed");
        }
        if fb.channel == FeedbackChannel::Session {
            result.messages.push(BaseMessage::system(fb.message));
        }
    }
}

/// 注入内容与可归属的插件来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectPayload {
    /// 注入进 agent 管线的原文。
    pub text: String,
    /// 插件域 slash 命令的插件名；其他注入来源为 `None`。
    pub plugin: Option<String>,
}

/// 命令拦截结果三态（Phase 5 Step 6 定案，计划代码形态）：
///
/// - [`InterceptOutcome::Handled`]：命令已完成（`Done` 映射——ok:true /
///   `push_done` 已调用，agent 不构建）
/// - [`InterceptOutcome::Inject`]：透传指令进 agent 管线（本 Phase 无命令
///   返回，预留；不 `push_done`——agent pump 负责）
/// - [`InterceptOutcome::PassThrough`]：未命中 / 词法非法 / 非 Immediate：
///   fall through 进 agent 管线（不报错，设计 §78）
pub enum InterceptOutcome {
    Handled(Box<PromptResult>),
    Inject(InjectPayload),
    PassThrough,
}

/// 命令拦截：检查 content 是否为已注册 slash 命令。
///
/// 返回 [`InterceptOutcome`] 三态（旧 `Option<PromptResult>` 退役）：
/// `Handled` = 已处理（agent 不构建）；`Inject` = 注入 agent 管线；
/// `PassThrough` = 继续走 agent 管线。
///
/// 执行方式由 [`CommandOutcome`] 承载（旧 `kind() != Immediate` 判断已删除）：
/// `Done` → `Handled`（emit_command_feedback → push_done）；`Inject` → 回传
/// `Inject`（不 push_done）；`Delegate` 本 Phase 无实现（恒 `Done`），
/// `unreachable!`（Phase 6 ui 域上送注册后接入）。
///
/// \[TRAP\] Immediate 命令路径绕过 agent event pump，必须手动调用 `sink.push_done()`。
/// 否则 TUI 界面永久卡在 loading 状态（issue_2026-05-29-immediate-command-missing-push-done）。
pub async fn intercept_immediate_command(req: InterceptRequest<'_>) -> InterceptOutcome {
    let text = req.content.text_content();
    let Some(stripped) = text.strip_prefix('/') else {
        return InterceptOutcome::PassThrough;
    };
    if stripped.is_empty() {
        return InterceptOutcome::PassThrough;
    }

    // 命令注册表查找经注入闭包（ACP 协议面注册表；接收已 strip `/` 前缀的
    // 命令文本，命令名 + 参数词法切分由注册表 resolve 统一完成，不变式 3）。
    let Some(resolved) = (req.command_lookup)(stripped) else {
        return InterceptOutcome::PassThrough;
    };

    // 插件域 slash 解析为同一种插件使用上下文：来源由路由表 provenance 声明，
    // 不从命令文本反推；后续指引与显式选择共用同一生成过程。
    let slash_plugin = match &resolved.entry.provenance.source {
        peri_acp_types::command::command_route::CommandSource::Plugin { name } => {
            Some(name.clone())
        }
        _ => None,
    };

    // 命令识别先于大历史投影构造：普通 prompt 在 resolve 失败时直接透传，
    // 不构造任何 `BaseMessage` 副本。命中命令后才在短作用域内派生一次。
    let history = req
        .history_payloads
        .iter()
        .filter_map(|payload| payload.as_message().cloned())
        .collect::<Vec<_>>();

    tracing::debug!(
        command = %resolved.entry.fullname,
        history_len = history.len(),
        "command intercepted"
    );

    // args 解析（Phase 5 Step 6）：构造 CommandContext 前消费 `resolved.args`
    // （词法切分由注册表 resolve 统一完成，不变式 3），调用
    // `resolved.entry.args_schema` 声明的解析器（Phase 1 ArgsSchema）。
    // 失败 → 不进入 handler，立即返回 `Done` + `feedback(Error)`（rewind
    // 现状语义泛化，设计 §81：错误不进会话、走 UI 通道）；
    // 成功 → `ParsedArgs` 经 `ctx.parsed_args` 传入 handler，handler 消费
    // 统一解析结果，不再自研解析（P1-1，验收标准第 2 条）。
    let parsed_args = match &resolved.entry.args_schema {
        Some(schema) => match schema.parse(&resolved.args) {
            Ok(parsed) => Some(parsed),
            Err(err) => {
                let name = resolved
                    .entry
                    .fullname
                    .rsplit(':')
                    .next()
                    .unwrap_or(&resolved.entry.fullname);
                let mut result = CommandResult {
                    messages: history,
                    stop_reason: PromptStopReason::EndTurn,
                    feedback: Some(CommandFeedback {
                        level: FeedbackLevel::Error,
                        message: format!("{name} 参数解析失败: {err}"),
                        channel: FeedbackChannel::UiOnly,
                    }),
                };
                emit_command_feedback(req.event_sink, req.session_id, &mut result).await;
                req.event_sink
                    .push_done(req.session_id, "end_turn", req.request_id)
                    .await;
                return InterceptOutcome::Handled(Box::new(PromptResult {
                    execution_binding: None,
                    persisted_payloads: req.history_payloads.to_vec(),
                    messages: result.messages,
                    ok: true,
                    stop_reason: result.stop_reason,
                    history_replaced_by_compaction: false,
                    persistence_inconsistent: false,
                    recall_items: Vec::new(),
                    pending_tasks: 0,
                    context_usage_tokens: None,
                    failure: None,
                }));
            }
        },
        None => None,
    };

    let commit_state = CompactionCommitState::default();
    let refresh_generation = commit_state.full_generation();
    let mut deps = peri_acp_types::command::DependencyBag::new();
    deps.insert(
        std::any::TypeId::of::<CompactionCommitState>(),
        Arc::new(commit_state.clone()),
    );
    let manual_refresh = req.frozen_refresh.clone().map(|refresh| {
        Arc::new(
            crate::session::exec::compact_pipeline::ProjectInstructionRefresh {
                refresh,
                task: Default::default(),
            },
        )
    });
    if let Some(refresh) = &manual_refresh {
        deps.insert(std::any::TypeId::of::<crate::session::exec::compact_pipeline::ProjectInstructionRefresh>(),refresh.clone());
    }
    if let Some(pool) = req.mcp_pool.clone() {
        deps.insert(
            std::any::TypeId::of::<Arc<dyn peri_acp_types::ports::McpPoolPort>>(),
            Arc::new(pool),
        );
    }
    if let Some(mailbox) = req.async_result_mailbox.clone() {
        deps.insert(
            std::any::TypeId::of::<crate::session::async_result_mailbox::AsyncResultMailbox>(),
            mailbox,
        );
    }
    if let Some(goal) = req.goal_controller.clone() {
        deps.insert(
            std::any::TypeId::of::<Arc<dyn peri_acp_types::goal::GoalController>>(),
            Arc::new(goal),
        );
    }
    let mut ctx = CommandContext::new(
        req.session_id.to_string(),
        history.clone(),
        req.cwd.to_string(),
        req.event_sink.clone(),
        req.cancel.clone(),
        deps,
    );
    // L5：compact 配置由装配点预填（env overrides 每轮重新应用，
    // 语义与原 compact_pipeline::load_compact_config 一致）。
    ctx.compact_config = (req.compact_config_loader)();
    ctx.auxiliary_model = req.auxiliary_model.clone();
    ctx.args = resolved.args;
    // 用户消息原文随上下文透传（AgentPassthrough 等 handler 交还 agent 管线
    // 用；skill 命中时原文含 `/skill-name` token，SkillPreloadMiddleware
    // 自动检测分支依赖原文，命令不被吞）。
    ctx.raw_text = req.content.text_content();
    // 拦截层存在 agent 管线：`CommandOutcome::Inject` 原文会替换用户消息进
    // 管线（McpSkillReleaser 依此放行，决策 A2；RPC 路径恒 false）。
    ctx.supports_inject = true;
    ctx.parsed_args = parsed_args;
    ctx.session_resources = req.session_resources.clone();
    ctx.thread_id = req.thread_id.clone();
    ctx.task_manager = Some(req.task_manager.clone());
    ctx.frozen_claude_md = req.frozen_claude_md.clone().map(Arc::new);
    ctx.frozen_claude_local_md = req.frozen_claude_local_md.clone().map(Arc::new);
    ctx.frozen_skill_summary = req.frozen_skill_summary.clone().map(Arc::new);
    // fork/bg-fork 复用的冻结 prompt（16_workflow 已删除（C2），与主
    // prompt 字节相同）
    ctx.frozen_system_prompt = req.frozen_system_prompt.clone().map(Arc::new);
    // Cancel wins readiness ties, but cannot erase a commit already made by the handler.
    let outcome = tokio::select! {
        biased;
        _ = req.cancel.cancelled() => {
            tracing::info!(session_id = %req.session_id, "command cancelled");
            CommandOutcome::Done(CommandResult {
                messages: history,
                stop_reason: PromptStopReason::Cancelled,
                feedback: None,
            })
        }
        r = resolved.entry.handler.execute(ctx) => r,
    };
    // Outcome 三态分发（Phase 5 Step 6；计划代码形态）：
    //   Done(r)   → emit_command_feedback（Step 1）→ push_done → Handled(PromptResult)
    //   Inject(s) → 不 push_done（agent pump 负责），回传 Inject
    //   Delegate(_) → 本 Phase 无实现（恒 Done），unreachable!（Phase 6 使用）
    match outcome {
        CommandOutcome::Done(mut result) => {
            // A cancelled store future can already have committed. Until confirmed,
            // the host must evict its hot snapshot and recover from durable storage.
            let mut persistence_inconsistent = commit_state.is_uncertain();
            let mut history_replaced_by_compaction = false;
            let mut committed_payloads = None;
            if !persistence_inconsistent && commit_state.has_committed() {
                if commit_state.full_generation() != refresh_generation
                    && !commit_state.is_uncertain()
                {
                    if let Some(refresh) = &manual_refresh {
                        refresh.run().await;
                    }
                }
                match restore_committed_context(
                    req.session_resources.as_ref(),
                    req.thread_id.as_ref(),
                )
                .await
                {
                    Ok((payloads, messages)) => {
                        committed_payloads = Some(payloads);
                        result.messages = messages;
                        history_replaced_by_compaction = true;
                    }
                    Err(error) => {
                        tracing::warn!(session_id = %req.session_id, error = %error, "committed command history reload failed");
                        persistence_inconsistent = true;
                    }
                }
            }
            let failure = persistence_inconsistent.then(|| {
                result.feedback = Some(CommandFeedback {
                    level: FeedbackLevel::Error,
                    message: "Conversation persistence is uncertain; reload the session to recover"
                        .into(),
                    channel: FeedbackChannel::UiOnly,
                });
                result.stop_reason = PromptStopReason::EndTurn;
                ExecutionFailure::internal(
                    "Conversation persistence is uncertain; reload the session to recover",
                )
            });
            // 反馈统一出口：handler.execute 之后、push_done 之前发射
            // CommandFeedback 事件（channel=Session 额外追加系统消息）。
            // [P2-1] 占位日志退役——事件通道已接入（Phase 5 Step 1）。
            emit_command_feedback(req.event_sink, req.session_id, &mut result).await;
            // Immediate 命令跳过 agent event pump，必须手动发送 push_done
            // 通知 TUI agent 执行完成，否则界面永久卡在 loading 状态。
            // 回带发起命令的 request_id，TUI 按 id 精确关闭对应 loading；
            // 无 RPC 绑定的路径为 None（TUI 回退代际兜底）。
            req.event_sink
                .push_done(
                    req.session_id,
                    crate::session::exec::executor_helpers::done_stop_reason(result.stop_reason),
                    req.request_id,
                )
                .await;
            let mut persisted_payloads =
                committed_payloads.unwrap_or_else(|| req.history_payloads.to_vec());
            let existing_ids = persisted_payloads
                .iter()
                .map(peri_acp_types::store::PersistedPayload::id)
                .collect::<std::collections::HashSet<_>>();
            persisted_payloads.extend(
                result
                    .messages
                    .iter()
                    .filter(|message| !existing_ids.contains(&message.id()))
                    .cloned()
                    .map(peri_acp_types::store::PersistedPayload::Message),
            );
            InterceptOutcome::Handled(Box::new(PromptResult {
                execution_binding: None,
                persisted_payloads,
                messages: result.messages,
                ok: !persistence_inconsistent,
                stop_reason: result.stop_reason,
                history_replaced_by_compaction,
                persistence_inconsistent,
                recall_items: Vec::new(),
                pending_tasks: 0,
                context_usage_tokens: None,
                failure,
            }))
        }
        CommandOutcome::Inject(payload) => InterceptOutcome::Inject(InjectPayload {
            text: payload,
            plugin: slash_plugin,
        }),
        CommandOutcome::Delegate(_) => {
            unreachable!("Delegate 本 Phase 无实现（恒 Done）；Phase 6 ui 域上送注册后接入")
        }
    }
}

async fn restore_committed_context(
    store: Option<&Arc<dyn SessionResources>>,
    thread_id: Option<&ThreadId>,
) -> anyhow::Result<(Vec<PersistedPayload>, Vec<BaseMessage>)> {
    let (store, thread_id) = store
        .zip(thread_id)
        .ok_or_else(|| anyhow::anyhow!("compact persistence is unavailable"))?;
    // 一次一致快照：inherit 区、自有 payload 与 flags 来自同一次读取，不再分三次
    // 取（分次读会把「先 payload 后 flags」的跨时刻结果当成一份历史）。命令提交后的
    // 权威上下文只含当前有效条目：已排除正文由收缩释放，读它就等于先全量再过滤。
    let snapshot = store
        .load_active_snapshot(thread_id)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let own = snapshot.payloads;
    let inherited = snapshot.inherited;
    let own_ids = own
        .iter()
        .map(PersistedPayload::id)
        .collect::<std::collections::HashSet<_>>();
    if inherited
        .payloads
        .iter()
        .any(|payload| own_ids.contains(&payload.id()))
    {
        anyhow::bail!("inherited context overlaps command own history");
    }
    let own_flags = snapshot.flags;
    let mut transcript = MessageTranscript::new()
        .with_ancestor_payloads(inherited.payloads)
        .with_own_payloads(own);
    transcript.set_flags_batch(inherited.flags);
    transcript.set_flags_batch(
        own_flags
            .into_iter()
            .filter(|(id, _)| own_ids.contains(id))
            .collect(),
    );
    let messages =
        crate::session::exec::compact_pipeline::assemble_compact_messages(&transcript, None)
            .messages;
    Ok((transcript.active_payloads(), messages))
}

impl<'request> Debug for InterceptRequest<'request> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InterceptRequest")
            .field("cwd", &self.cwd)
            .field("session_id", &self.session_id)
            .field(
                "session_resources_present",
                &self.session_resources.is_some(),
            )
            .field("thread_id_present", &self.thread_id.is_some())
            .field("request_id_present", &self.request_id.is_some())
            .field("frozen_claude_md_present", &self.frozen_claude_md.is_some())
            .field(
                "frozen_claude_local_md_present",
                &self.frozen_claude_local_md.is_some(),
            )
            .field(
                "frozen_skill_summary_present",
                &self.frozen_skill_summary.is_some(),
            )
            .field(
                "frozen_system_prompt_present",
                &self.frozen_system_prompt.is_some(),
            )
            .field("mcp_pool_present", &self.mcp_pool.is_some())
            .field(
                "async_result_mailbox_present",
                &self.async_result_mailbox.is_some(),
            )
            .finish_non_exhaustive()
    }
}

impl Debug for InterceptOutcome {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let variant = match self {
            Self::Handled(..) => "Handled",
            Self::Inject(..) => "Inject",
            Self::PassThrough => "PassThrough",
        };
        formatter
            .debug_tuple("InterceptOutcome")
            .field(&variant)
            .finish()
    }
}
