//! Implementation of the APIs re-exported by the parent module.

use super::AgentOverrides;
use super::AgentRuntime;
use super::Arc;
use super::AtomicBool;
use super::BaseMessage;
use super::CancellationToken;
use super::CommandRegistry;
use super::DashMap;
use super::HashMap;
use super::LlmProvider;
use super::McpSkillRegistry;
use super::PeriCaps;
use super::PeriConfig;
use super::RouteEntry;
use super::SessionActivation;
use super::SessionResources;
use super::SharedPermissionMode;
use super::ThreadId;
use super::Utc;
use super::WorkState;

/// 后台任务管理器工厂（装配注入面）：session 创建时调用一次，产出 per-session
/// 的 `Arc<dyn TaskManager>`（Agent 层 per-session 聚合：registry + bg shell 执行；
/// 随 session 创建/销毁）。实现类由部署装配点提供（host 装配面），ACP 协议面
/// 只持有契约 `peri_acp_types::tasks::TaskManager`。
pub type TaskManagerFactory =
    Arc<dyn Fn() -> Arc<dyn peri_acp_types::tasks::TaskManager> + Send + Sync>;

/// Live session state shared by prompts, background delivery, and cancellation.
/// Runtime ownership here is rebuilt from persisted facts after a cold load.
pub struct AcpSession {
    pub session_id: String,
    pub thread_id: ThreadId,
    pub cwd: String,
    pub cancel_token: CancellationToken,
    pub state_messages: Vec<BaseMessage>,
    pub created_at: chrono::DateTime<Utc>,
    /// 当前激活的 provider ID（对应 PeriConfig.config.providers 中的 id）
    pub provider_id: String,
    /// 当前激活的模型别名（"opus"/"sonnet"/"haiku"）
    pub model_alias: String,
    /// 每会话独立的权限模式
    pub permission_mode: Arc<SharedPermissionMode>,
    /// 每会话独立的 Coordinator 模式（内存态；`beta_enabled` 来自冻结 flag +
    /// 显式槽位关闭集）
    pub coordinator_mode: Arc<peri_acp_types::coordinator::CoordinatorMode>,
    /// 运行时 agent 实例（根 agent + 子 agent）
    pub active_agents: HashMap<ThreadId, AgentRuntime>,
    /// Goal steering 状态（session 级，跨 prompt 共享）
    pub goal_state: crate::session::goal_state::GoalState,
    /// 统一收件箱（session 级共享，所有路径用）
    ///
    /// v2 stages 使用独立类型
    /// `peri_acp_types::session::MessageQueue`（富类型，带 Kind/Source）。
    /// 每轮 v2 路径调用 `build_stage_context` 时传入此实例的 clone，
    /// 让 main agent 与 SubAgent / Hook / GoalSteering 互可见彼此的
    /// deferred / info 消息。
    ///
    /// 内部 `Arc<Mutex<VecDeque>> + Arc<Notify>`，clone 共享底层。
    pub v2_message_queue: peri_acp_types::session::MessageQueue,
    pub(crate) activation: Arc<SessionActivation>,
    /// Session-level inbox (await-wake wrapper around v2_message_queue).
    ///
    /// Created lazily on first access via `SessionManager::session_inbox_for`.
    /// Used by the executor to block during idle (`await_wake`) and by
    /// `AsyncRouter` to push bg_results/workflow events with wake notification.
    ///
    /// `None` means the session doesn't support async wake (e.g., print mode
    /// without a SessionManager). The executor falls back to direct return.
    pub session_inbox: Option<Arc<peri_acp_types::session::SessionInbox>>,
    /// Agent-owned user input lifecycle, shared across prompt attempts.
    pub(crate) user_input_mailbox:
        Option<Arc<peri_agent::session::user_input_mailbox::UserInputMailbox>>,
    /// 会话级后台结果处理责任 owner（跨 prompt 复用；关闭会话即释放）。
    pub(crate) async_result_mailbox:
        Arc<peri_agent::session::async_result_mailbox::AsyncResultMailbox>,
    /// Bounded runtime evidence, retained across normal prompts and dropped on cold load.
    pub(crate) compact_exposure:
        Arc<parking_lot::Mutex<peri_agent::agent::compact_v2::exposure::ExposureLedger>>,
    pub(crate) user_input_events_cancel: CancellationToken,
    /// Session 级 cron bridge（lazy-init，跨 turn 存活；close_session 时随本结构 drop）。
    pub cron_bridge: Option<crate::session::cron_bridge::SessionCronBridge>,
    /// 后台任务管理器（Agent 层 per-session 聚合：registry + bg shell 执行；
    /// 随 session 创建/销毁，close_session 时 cancel_all 取消 owned 任务）
    pub task_manager: Arc<dyn peri_acp_types::tasks::TaskManager>,
    /// The ACP task event stream is bound once per session runtime.
    pub(crate) task_events_started: std::sync::atomic::AtomicBool,
    /// 冷 child 恢复的待投递父 thread 与本次恢复的稳定种子：该会话下一次 turn
    /// 结束后投递结果通知。
    ///
    /// 挂在会话实例上而不是续跑请求上：本轮能由启动门、激活监听或用户 prompt
    /// 任何一条路径发起，投递都只发生一次（收尾取走即清空）。种子取本次恢复提醒
    /// 的稳定 ID；同一 child 的多次恢复不能共用结果消息身份。
    pub(crate) recovery_parent: parking_lot::Mutex<Option<crate::session::RecoveryDelivery>>,
    /// 恢复启动在 Receive 前失败或因等待子线程而延期（仅进程内）。
    ///
    /// 由 prompt dispatch 写入、下一次显式进入 take 并清除：允许采纳同一提醒重试，
    /// 不自动重试，也不新增持久相位。
    pub(crate) recovery_launch_failed: std::sync::atomic::AtomicBool,
    /// 恢复准备失败且分类为不可执行时的执行阻断（仅内存，不持久化）。
    ///
    /// 每次 `session/resume` 重新尝试恢复：成功清除，失败按当前分类重设。
    pub(crate) recovery_execution_block:
        parking_lot::Mutex<Option<peri_acp_types::recovery::RecoveryFailureView>>,
    pub(crate) task_events_cancel: CancellationToken,
    /// idle-suspended 标志：executor 在 await_wake 挂起期间置 true（跨 turn
    /// 持久，Arc 共享）。宿主 `dispatch_prompt_turn` 据此把挂起期间到达的
    /// 用户 prompt 注入 inbox 唤醒 loop（而非在 prompt lock 上阻塞）。
    pub idle_suspended: Arc<AtomicBool>,
    /// Session 级 MCP skill 远端注册表（发现任务写入，Skills 侧读取合并；
    /// 随本结构 drop 释放，杜绝全局挂点——验收 14）。
    pub mcp_skill_registry: Arc<McpSkillRegistry>,
    /// Session 级命令注册表（随 session 创建初始化并注册内置命令；跨轮常驻，
    /// 动态注入条目不因轮次丢失；随本结构 drop 释放，杜绝全局挂点）。
    pub command_registry: Arc<CommandRegistry>,
    pub(crate) mcp_subscription: Option<Arc<dyn peri_acp_types::mcp::McpSubscriptionPort>>,
}

pub(super) struct SessionManagerInner {
    pub(super) sessions: Arc<DashMap<String, AcpSession>>,
    /// 会话资源门面（会话行为唯一入口）：SessionManager 只转发句柄，不另持裸存储。
    pub(super) session_resources: Arc<dyn SessionResources>,
    pub(super) provider: LlmProvider,
    pub(super) peri_config: Arc<PeriConfig>,
    pub(super) permission_mode: Arc<SharedPermissionMode>,
    /// Global agent overrides from CLI --agent flag (applied to all sessions)
    pub agent_overrides: Option<AgentOverrides>,
    /// initialize 阶段暂存的 peri caps（尚未关联到具体 session）。
    /// session/new 时 clone 写入 caps_registry；协商值保留（不再清空），
    /// 供同一 server 进程内第 2+ 个 session 复用（S1.1，防 stdio 多 session 门控错乱）。
    pub pending_caps: parking_lot::Mutex<Option<PeriCaps>>,
    /// Peri 自定义能力注册表（per-session）。
    /// Key: session_id。使用 Arc<DashMap<...>> 以支持 clone 共享。
    pub caps_registry: Arc<DashMap<String, PeriCaps>>,
    /// 全局 CronScheduler（TUI/stdio 进程共享）。None = 不启用 cron 注入。
    pub cron_scheduler: Option<Arc<dyn peri_acp_types::cron::CronSchedulerPort>>,
    pub cron_mcp: parking_lot::Mutex<Option<Arc<dyn peri_acp_types::ports::McpPoolPort>>>,
    /// Host 统一 continuation scheduler 的 cron 入口；server 启动后绑定。
    pub cron_continuation_tx: parking_lot::Mutex<
        Option<tokio::sync::mpsc::UnboundedSender<peri_acp_types::cron::CronContinuationRequest>>,
    >,
    /// MCP subscriptions 桥接端口（装配注入；session 创建时注册 inbox，
    /// close_session 时注销——订阅通知唤醒 agent 的通道，同 cron 模式）。
    pub mcp_subscription: Option<Arc<dyn peri_acp_types::mcp::McpSubscriptionPort>>,
    /// Skills 扫描端口（装配注入；frozen 数据构建的 agents/skills 扫描经此访问）。
    pub agent_catalog: Arc<dyn peri_acp_types::ports::AgentCatalogPort>,
    /// 插件命令静态条目（Phase 6 B2 预转；会话创建时按
    /// 内置 → 本地 skills（C1）→ 插件 顺序 register_all）。
    pub plugin_command_entries: Vec<RouteEntry>,
    /// 后台任务管理器工厂（装配注入面）：每次 session 创建时调用一次，产出
    /// per-session 的 `Arc<dyn TaskManager>`（Agent 层 per-session 聚合）。
    /// None = 未注入时 fallback `NoopTaskManager`（print 等无 bg 场景）。
    pub task_manager_factory: Option<TaskManagerFactory>,
    /// 恢复动作冷装配的子实例登记（按 child session id）。
    pub(super) recovered_children: Arc<DashMap<String, RecoveredChild>>,
    /// 宿主/窗口运行期身份与 Board 槽位持有者：同窗口跨会话/恢复复用，
    /// 只作诊断与同机唤醒所有权文件名之外的元数据，不写入任务/消息/DB。
    pub(super) board_window: peri_mcp_board::WindowInstance,
}

/// Session-scoped registry and configuration shared across ACP requests.
/// Clones refer to the same live sessions and activation state.
#[derive(Clone)]
pub struct SessionManager {
    pub(super) inner: Arc<SessionManagerInner>,
}

/// 冷 child 恢复的一次结算投递：父 thread、本次恢复的稳定种子与父级运行登记。
///
/// 种子取本次恢复提醒的稳定 ID。同一 child 被再次恢复时，新提醒带来新种子，
/// 结果消息身份随之改变；重复投递同一次恢复才得到同一 ID（幂等 no-op）。
#[derive(Clone)]
pub(crate) struct RecoveryDelivery {
    pub(crate) parent: ThreadId,
    pub(crate) seed: Option<peri_acp_types::messages::MessageId>,
    /// 恢复准入时向本线程回报的候选。任务登记晚于准入，单查运行时可能漏掉它们。
    pub(crate) children: Arc<[ThreadId]>,
    /// 本次 turn 在直接父级 TaskManager / `active_agents` 的运行登记。
    ///
    /// 只在 turn 真正获得准入后挂上；结算或早失败时收尾。父级未 live 时保持
    /// `None`，父级之后进入由恢复协调做 adoption。
    pub(crate) task: Option<RecoveryTaskBinding>,
}

/// 恢复动作冷装配的子实例登记：父树整树删除时按树根与记录代次回收。
///
/// 恢复 child 没有客户端会话绑定，客户端只删除父会话；持久行随整树删除后，
/// 请求级 close 会因 `NotFound` 在清理本地状态前早退。记录因此挂在 SessionManager
/// 上，按「树根 + 代次」只回收本次恢复创建、且仍为同一实例的 child。
#[derive(Clone, Debug)]
pub(crate) struct RecoveredChild {
    pub(crate) child_session_id: String,
    pub(crate) root_thread_id: ThreadId,
    pub(crate) session_generation: u64,
}

/// 恢复 child 在直接父级的一次运行登记（不持久化，随会话实例释放）。
#[derive(Clone)]
pub(crate) struct RecoveryTaskBinding {
    pub(crate) parent: ThreadId,
    pub(crate) parent_session_id: String,
    pub(crate) child: ThreadId,
    pub(crate) task_id: String,
    pub(crate) cancel_token: CancellationToken,
    pub(crate) ticket: peri_acp_types::tasks::TaskRegistrationTicket,
}

impl AcpSession {
    /// 登记冷 child 恢复的父 thread（Host 恢复协调在接纳提醒后调用）。
    ///
    /// 已有带运行登记的投递尚未结算时拒绝替换：新准入不得覆盖尚未收尾的父任务，
    /// 调用方按 `AlreadyRunning` 跳过本次注入。
    pub(crate) fn record_recovery_parent(
        &self,
        parent: ThreadId,
        seed: Option<peri_acp_types::messages::MessageId>,
        children: &[ThreadId],
    ) -> bool {
        let mut slot = self.recovery_parent.lock();
        if slot
            .as_ref()
            .is_some_and(|delivery| delivery.task.is_some())
        {
            return false;
        }
        *slot = Some(RecoveryDelivery {
            parent,
            seed,
            children: Arc::from(children),
            task: None,
        });
        true
    }

    /// 在待结算投递上登记本次 turn 的父级任务；已有登记或投递已结算时拒绝。
    ///
    /// 任务注册与投递槽在同一把锁内完成：结算取走投递与本次登记只能有一个先发生，
    /// 不存在「任务已注册但投递已被取走」的幽灵登记。
    pub(crate) fn register_recovery_task(
        &self,
        parent: ThreadId,
        parent_session_id: String,
        child: ThreadId,
        cancel_token: CancellationToken,
        task_manager: &Arc<dyn peri_acp_types::tasks::TaskManager>,
    ) -> Result<bool, String> {
        let mut slot = self.recovery_parent.lock();
        let Some(delivery) = slot.as_mut() else {
            return Ok(false);
        };
        if delivery.parent != parent || delivery.task.is_some() {
            return Ok(false);
        }
        let task_id = child.to_string();
        let ticket = task_manager
            .register_live_agent(peri_acp_types::tasks::LiveAgentRegistration {
                task_id: task_id.clone(),
                child_thread_id: child.to_string(),
                summary: "recovered subagent".to_owned(),
                queue: self.v2_message_queue.clone(),
                cancel: cancel_token.clone(),
            })
            .map_err(|error| format!("parent task projection rejected the child: {error}"))?;
        delivery.task = Some(RecoveryTaskBinding {
            parent,
            parent_session_id,
            child,
            task_id,
            cancel_token,
            ticket,
        });
        Ok(true)
    }

    /// 只读查看待投递的父 thread：用于在 turn 开始前决定本轮是否走恢复结算。
    pub(crate) fn recovery_parent(&self) -> Option<ThreadId> {
        self.recovery_parent
            .lock()
            .as_ref()
            .map(|delivery| delivery.parent.clone())
    }

    /// 取走待投递的父 thread 与本次恢复种子：一次 turn 只投递一次。
    pub(crate) fn take_recovery_parent(&self) -> Option<RecoveryDelivery> {
        self.recovery_parent.lock().take()
    }

    /// 允许下一次显式进入采纳原提醒，不主动调度。
    pub(crate) fn allow_recovery_readmission(&self) {
        self.recovery_launch_failed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// 早失败与等待子线程共用同一份重新准入资格。
    pub(crate) fn mark_recovery_launch_failed(&self) {
        self.allow_recovery_readmission();
    }

    /// 读取并清除恢复启动早失败事实：同一次失败最多触发一次重新准入。
    pub(crate) fn take_recovery_launch_failed(&self) -> bool {
        self.recovery_launch_failed
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }

    /// 仅测试：当前是否仍保留恢复启动早失败标记。
    #[cfg(test)]
    pub(crate) fn recovery_launch_failed(&self) -> bool {
        self.recovery_launch_failed
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// 设置执行阻断：恢复准备失败且当前分类不可执行。
    pub(crate) fn set_recovery_execution_block(
        &self,
        failure: peri_acp_types::recovery::RecoveryFailureView,
    ) {
        *self.recovery_execution_block.lock() = Some(failure);
    }

    /// 每次新的 load/resume 或恢复成功都清除旧阻断。
    pub(crate) fn clear_recovery_execution_block(&self) {
        *self.recovery_execution_block.lock() = None;
    }

    /// 当前执行阻断；只由服务端 prompt 准入读取。
    pub(crate) fn recovery_execution_block(
        &self,
    ) -> Option<peri_acp_types::recovery::RecoveryFailureView> {
        self.recovery_execution_block.lock().clone()
    }

    /// Close the same resources again after Incomplete; no registry guard crosses await.
    ///
    /// 停驻 child 的保留消息必须经既有 `close_child_resources` 结算；只关闭本会话
    /// 任务 scope 会让 done child 的 passive MQ 行跨进程残留
    /// （`docs/design/16-session-async-tasks.md`「Child 有界收尾」）。子资源失败与任务排空结果一并
    /// 上报，保留记录供退出重试。
    pub(crate) async fn close_resources(&self) -> bool {
        if let Some(mailbox) = &self.user_input_mailbox {
            mailbox.invalidate();
        }
        self.user_input_events_cancel.cancel();
        peri_acp_types::session::cancel_all_agents(self.active_agents.values());
        self.cancel_token.cancel();
        let children_settled = match self.task_manager.close_child_resources().await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(
                    session_id = %self.session_id,
                    %error,
                    "session close left dormant child resources unsettled"
                );
                false
            }
        };
        let tasks_settled = self.task_manager.shutdown().await
            == peri_acp_types::tasks::TaskShutdownReport::Complete;
        children_settled && tasks_settled && self.active_agents.is_empty()
    }
}

impl SessionManager {
    #[allow(clippy::too_many_arguments)] // 装配注入面：端口/工厂逐项注入，L5 装配迁出后可分组
    pub fn new(
        session_resources: Arc<dyn SessionResources>,
        provider: LlmProvider,
        peri_config: Arc<PeriConfig>,
        permission_mode: Arc<SharedPermissionMode>,
        agent_overrides: Option<AgentOverrides>,
        cron_scheduler: Option<Arc<dyn peri_acp_types::cron::CronSchedulerPort>>,
        mcp_subscription: Option<Arc<dyn peri_acp_types::mcp::McpSubscriptionPort>>,
        task_manager_factory: Option<TaskManagerFactory>,
        agent_catalog: Arc<dyn peri_acp_types::ports::AgentCatalogPort>,
        plugin_command_entries: Vec<RouteEntry>,
    ) -> Self {
        Self {
            inner: Arc::new(SessionManagerInner {
                sessions: Arc::new(DashMap::new()),
                session_resources,
                provider,
                peri_config,
                permission_mode,
                agent_overrides,
                pending_caps: parking_lot::Mutex::new(None),
                caps_registry: Arc::new(DashMap::new()),
                cron_scheduler,
                cron_mcp: parking_lot::Mutex::new(None),
                cron_continuation_tx: parking_lot::Mutex::new(None),
                mcp_subscription,
                agent_catalog,
                plugin_command_entries,
                task_manager_factory,
                recovered_children: Arc::new(DashMap::new()),
                board_window: peri_mcp_board::WindowInstance::new(),
            }),
        }
    }

    /// 本宿主/窗口的 Board 窗口运行时身份（同窗口会话共享）。
    pub(crate) fn board_window(&self) -> &peri_mcp_board::WindowInstance {
        &self.inner.board_window
    }

    pub(crate) fn share_registry_with(&mut self, host: &SessionManager) {
        let inner = Arc::get_mut(&mut self.inner).expect("fresh session manager");
        inner.sessions = Arc::clone(&host.inner.sessions);
        inner.caps_registry = Arc::clone(&host.inner.caps_registry);
        inner.recovered_children = Arc::clone(&host.inner.recovered_children);
        inner.board_window = host.inner.board_window.clone();
        *inner.pending_caps.lock() = host.inner.pending_caps.lock().clone();
        *inner.cron_continuation_tx.lock() = host.inner.cron_continuation_tx.lock().clone();
        // The bridge keeps this environment's scheduler: sharing the host scheduler
        // would disconnect MCP registrations and broadcast across sessions.
    }

    /// 使用指定 session_id 创建会话（用于 session/resume）
    pub async fn new_session_with_id(&self, session_id: &str, cwd: &str) -> anyhow::Result<()> {
        if self.inner.sessions.contains_key(session_id) {
            return Ok(());
        }

        let thread_id = ThreadId::from(session_id.to_string());
        let session = self.build_session(session_id, thread_id, cwd);

        self.inner.sessions.insert(session_id.to_string(), session);
        Ok(())
    }

    pub(crate) async fn drain_session_tasks(&self, session_id: &str) -> bool {
        self.pre_close_session(session_id);
        let manager = self
            .inner
            .sessions
            .get(session_id)
            .map(|session| session.task_manager.clone());
        match manager {
            Some(manager) => {
                manager.shutdown().await == peri_acp_types::tasks::TaskShutdownReport::Complete
            }
            None => true,
        }
    }

    pub async fn close_session(&self, session_id: &str) -> anyhow::Result<()> {
        if !self.drain_session_tasks(session_id).await {
            anyhow::bail!("Session close incomplete: background tasks are still active");
        }
        if let Some(session) = self.take_for_close(session_id) {
            if !session.close_resources().await {
                self.inner.sessions.insert(session_id.to_owned(), session);
                anyhow::bail!("Session close incomplete: owned resources are still active");
            }
        }
        // 会话已确定性退出：caps 是 session 级登记，成功关闭后离开本进程视图；
        // 上面的失败分支保留它，会话仍可续聊。同 ID 重新 load 会按当前连接重建（#465）。
        self.inner.caps_registry.remove(session_id);
        Ok(())
    }

    /// Transfer the removed record to the host's retryable exit context.
    pub(crate) fn take_for_close(&self, session_id: &str) -> Option<AcpSession> {
        // 恢复登记不在这里移除：资源收口仍可能失败并把会话放回，删除流程需要
        // 凭登记重试回收；由确定性退出完成的调用方在成功路径清理。
        self.inner.sessions.remove(session_id).map(|(_, session)| {
            session.task_events_cancel.cancel();
            if let Some(port) = &session.mcp_subscription {
                port.unregister_inbox(session_id);
            }
            session
        })
    }

    /// 记录本次恢复冷装配的 child：父树整树删除时按树根与代次回收。
    pub(crate) fn record_recovered_child(
        &self,
        child_session_id: &str,
        root_thread_id: &ThreadId,
        session_generation: u64,
    ) {
        self.inner.recovered_children.insert(
            child_session_id.to_owned(),
            RecoveredChild {
                child_session_id: child_session_id.to_owned(),
                root_thread_id: root_thread_id.clone(),
                session_generation,
            },
        );
    }

    /// 该父树内仍登记的恢复 child（删除整树后按记录逐个收口）。
    pub(crate) fn recovered_children_of_tree(&self, root_thread_id: &str) -> Vec<RecoveredChild> {
        self.inner
            .recovered_children
            .iter()
            .filter(|entry| entry.value().root_thread_id == root_thread_id)
            .map(|entry| entry.value().clone())
            .collect()
    }

    /// 移除单条恢复登记：实例已关闭、代次已推进或回收完成。
    pub(crate) fn forget_recovered_child(&self, child_session_id: &str) {
        self.inner.recovered_children.remove(child_session_id);
    }

    /// Begin terminal shutdown without removing the record needed by a
    /// cooperatively unwinding prompt.
    pub(crate) fn pre_close_session(&self, session_id: &str) {
        if let Some(session) = self.inner.sessions.get(session_id) {
            session.task_events_cancel.cancel();
            if let Some(mailbox) = &session.user_input_mailbox {
                mailbox.invalidate();
            }
            session.user_input_events_cancel.cancel();

            peri_acp_types::session::cancel_cascade_agents(session.active_agents.values());
            session.cancel_token.cancel();
            session.task_manager.cancel_all();
            // blocked goal 的周期恢复不能越过会话关闭继续唤醒。
            session.goal_state.cancel_recovery();
        }
    }

    /// Stable session identity snapshot for the host EOF transaction.
    pub(crate) fn session_ids(&self) -> Vec<String> {
        self.inner
            .sessions
            .iter()
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// 会话资源门面句柄（AcpSession 之外的会话行为入口）。
    #[must_use]
    pub fn session_resources(&self) -> &Arc<dyn SessionResources> {
        &self.inner.session_resources
    }

    pub fn get_session(
        &self,
        session_id: &str,
    ) -> Option<dashmap::mapref::one::Ref<'_, String, AcpSession>> {
        self.inner.sessions.get(session_id)
    }

    /// 会话级 Coordinator 模式句柄（命令、命令投影与 stage 装配共用同一份）。
    pub fn coordinator_mode_for(
        &self,
        session_id: &str,
    ) -> Option<Arc<peri_acp_types::coordinator::CoordinatorMode>> {
        self.inner
            .sessions
            .get(session_id)
            .map(|session| Arc::clone(&session.coordinator_mode))
    }

    /// 用会话冻结值初始化模式：`coordinator-v1` 开启且两槽未被显式关闭时默认激活。
    /// 只在会话发布点调用；模式没有用户命令开关，`active` 与 beta 可用值同源。
    pub(crate) fn set_coordinator_beta_enabled(&self, session_id: &str, enabled: bool) {
        if let Some(session) = self.inner.sessions.get(session_id) {
            session.coordinator_mode.set_beta_enabled(enabled);
            session.coordinator_mode.set_active(enabled);
        }
    }

    pub fn get_session_mut(
        &self,
        session_id: &str,
    ) -> Option<dashmap::mapref::one::RefMut<'_, String, AcpSession>> {
        self.inner.sessions.get_mut(session_id)
    }

    #[must_use]
    pub fn inner_sessions(&self) -> &DashMap<String, AcpSession> {
        &self.inner.sessions
    }

    pub async fn cancel_session(&self, session_id: &str) {
        if let Some(mut session) = self.inner.sessions.get_mut(session_id) {
            if let Some(mailbox) = &session.user_input_mailbox {
                mailbox.stop().await;
            }
            // Cascade/Independent 判定与终止执行归 Agent 层（L5：cancel 最终
            // 执行权在 Agent，top-level.md §2/§9）；此处仅定位并传递注册表。
            peri_acp_types::session::cancel_cascade_agents(session.active_agents.values());

            // Cancel the current token so all clones (held by link tasks,
            // permission loops) detect cancellation. Then replace with a fresh
            // token so subsequent prompts on the same session are not affected.
            // CancellationToken has no reset() — once cancelled it stays cancelled.
            session.cancel_token.cancel();
            session.cancel_token = CancellationToken::new();
            // 用户取消同样终止当前恢复周期，避免定时器在用户取消后唤醒会话。
            session.goal_state.cancel_recovery();
        }
    }

    #[must_use]
    pub fn provider(&self) -> &LlmProvider {
        &self.inner.provider
    }

    #[must_use]
    pub fn peri_config(&self) -> &Arc<PeriConfig> {
        &self.inner.peri_config
    }

    #[must_use]
    pub fn permission_mode(&self) -> &Arc<SharedPermissionMode> {
        &self.inner.permission_mode
    }

    pub fn agent_overrides(&self) -> Option<&AgentOverrides> {
        self.inner.agent_overrides.as_ref()
    }

    /// 确保指定 session 在 SessionManager 中存在 AcpSession 记录，
    /// 用于支撑 cascade cancel 子 agent 与 goal_state 跨 prompt 共享。
    ///
    /// 如果 session 已存在则 no-op；否则插入一个空 history 的 AcpSession。
    /// TUI/stdio 调用方仍自行维护 history/frozen/agent_pool 等字段，
    /// SessionManager 只负责 active_agents / goal_state 维度。
    pub fn ensure_session(&self, session_id: &str, cwd: &str) {
        self.ensure_session_with_task_manager(session_id, cwd, None)
    }

    /// [`Self::ensure_session`] 的携带外部 `TaskManager` 变体（AW3-11）。
    ///
    /// 会话环境装配（`SessionEnvironment::assemble`）先产出 per-session manager 并
    /// 经 builtin 上下文送进 pool 的 `workspace` 实例，登记 `AcpSession` 时传入**同一
    /// 份** `Arc`，使「送进 builtin 的 == 会话持有的」可观察（`Arc::ptr_eq`）。
    /// `None` 与 [`Self::ensure_session`] 完全同语义：走装配注入的工厂，未注入则
    /// fallback `NoopTaskManager`。
    pub fn ensure_session_with_task_manager(
        &self,
        session_id: &str,
        cwd: &str,
        task_manager: Option<Arc<dyn peri_acp_types::tasks::TaskManager>>,
    ) {
        if !self.inner.sessions.contains_key(session_id) {
            let thread_id = ThreadId::from(session_id.to_string());
            let session =
                self.build_session_with_task_manager(session_id, thread_id, cwd, task_manager);
            self.inner.sessions.insert(session_id.to_string(), session);
        }
        // 在 session 发布边界立即订阅，避免首个 turn 前到点的 trigger 丢失。
        // cron_bridge_for 本身幂等，既有 session 与 first-turn 调用均不会重复订阅。
        self.cron_bridge_for(session_id);
    }

    /// 取消指定 session 的所有 cascade 子 agent（暴露给 TUI/stdio 用于 session/cancel）。
    pub fn cancel_cascade_children_for(&self, session_id: &str) {
        let cancelled = match self.inner.sessions.get(session_id) {
            Some(session) => session.cancel_cascade_children(),
            None => return,
        };
        if cancelled.is_empty() {
            return;
        }
        // 停止意图在取消之后落库：受取消影响的对象必须保留显式停止，随后各自的收尾
        // 不得把它们改回可自动续跑。落库不阻塞取消本身，因此交给独立任务。
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::warn!(
                session_id,
                cancelled = cancelled.len(),
                "cascade stop intent not persisted: no async runtime"
            );
            return;
        };
        let resources = Arc::clone(self.session_resources());
        handle.spawn(async move {
            for thread_id in cancelled {
                if let Err(error) = resources
                    .set_work_state(&thread_id, WorkState::Stopped)
                    .await
                {
                    tracing::warn!(%thread_id, %error, "cascade child work state write failed");
                }
            }
        });
    }
}

impl AcpSession {
    /// 取消指定 agent 的所有 cascade 子 agent，并返回被取消的 thread 身份。
    ///
    /// 薄委托：Cascade/Independent 判定与终止执行归 Agent 层
    /// （`peri_acp_types::session::cancel_cascade_agents_collecting`，L5 cancel
    /// 最终执行权归位）；本方法仅定位（持有 active_agents 注册表）。
    pub fn cancel_cascade_children(&self) -> Vec<ThreadId> {
        peri_acp_types::session::cancel_cascade_agents_collecting(self.active_agents.values())
    }

    /// 取消所有 agent（session 结束时）
    pub fn cancel_all_agents(&self) {
        peri_acp_types::session::cancel_all_agents(self.active_agents.values());
    }
}
