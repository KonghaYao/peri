use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use peri_acp_types::session_resources::{
    ActiveSessionSnapshot, BindingState, ChildResumeClaim, ChildSnapshot, FrozenState, NewSession,
    NewSessionMeta, SessionResourceErrorKind, SessionResources,
};
use peri_acp_types::store::InheritedContext;
use peri_acp_types::tasks::TaskManager as _;
use peri_acp_types::thread::{AgentStatus, CancelPolicy, ThreadId, WorkState};
use peri_acp_types::workflow::{AgentRunParams, BoardWorker};
use peri_acp_types::workspace::SessionBinding;

use crate::agent::workflow::agent::WorkflowAgentContext;

pub(super) struct WorkflowExecution {
    pub(super) session_id: String,
    pub(super) parent_id: String,
    pub(super) resources: Arc<dyn SessionResources>,
    restored: Option<ActiveSessionSnapshot>,
    guard: Option<Arc<dyn Send + Sync>>,
    claim: Option<Arc<dyn ChildResumeClaim>>,
}

impl WorkflowExecution {
    pub(super) async fn prepare(
        context: &WorkflowAgentContext,
        params: &AgentRunParams,
        worker: Option<&BoardWorker>,
    ) -> Result<Self, String> {
        let resources = context
            .session_resources
            .clone()
            .ok_or("Blocked: workflow session resources unavailable")?;
        let parent_id = context
            .session_id
            .as_ref()
            .ok_or("Blocked: workflow initiating session identity unavailable")?;
        // Workflow 子会话的继承区为空，准入和祖先遍历都不需要消息正文。
        let binding = resources
            .load_session_binding(parent_id)
            .await
            .map_err(|error| error.to_string())?;
        let BindingState::Bound(binding) = binding else {
            return Err("Blocked: workflow parent execution binding unavailable".into());
        };
        let frozen = resources
            .load_frozen_state(parent_id)
            .await
            .map_err(|error| error.to_string())?;
        let FrozenState::Present(frozen) = frozen else {
            return Err("Blocked: workflow parent frozen authorization unavailable".into());
        };
        let root_id = execution_root(resources.as_ref(), parent_id, &context.cwd).await?;
        let (session_id, title) = if let Some(worker) = worker {
            if context.profile.child.admit != crate::agent::profile::ChildAdmit::Board
                || worker.task_id.trim().is_empty()
                || uuid::Uuid::parse_str(&worker.thread_id).is_err()
            {
                return Err("Blocked: invalid Board worker identity or execution profile".into());
            }
            if context
                .middleware_factory
                .mcp_pool()
                .and_then(|pool| pool.agent_session_binding(&worker.thread_id))
                .is_some_and(|(_, _, manager)| !manager.is_execution_idle())
            {
                return Err("Blocked: previous Board execution has not drained".into());
            }
            (worker.progress)("loading");
            let title = format!("workflow:board:task:{}", worker.task_id);
            // A crash can happen after saving the child but before the host
            // records its creation. Never recreate over that existing thread.
            match resources.load_session_meta(&worker.thread_id).await {
                Ok(_) => {
                    return Self::restore(resources, worker, &title, &binding, &context.cwd).await
                }
                Err(error) if matches!(error.kind(), SessionResourceErrorKind::NotFound) => {
                    if worker.resume {
                        return Err("Blocked: bound Board worker session is missing".into());
                    }
                }
                Err(error) => return Err(error.to_string()),
            }
            (worker.thread_id.clone(), title)
        } else {
            (
                uuid::Uuid::now_v7().to_string(),
                format!("workflow:{}:{}", params.run_id, params.agent_id),
            )
        };
        resources
            .save_child(&ChildSnapshot {
                target: NewSession {
                    thread_id: session_id.clone(),
                    created_at: peri_time::now_utc_rfc3339(),
                    meta: NewSessionMeta {
                        title: Some(title),
                        cwd: context.cwd.clone(),
                        parent_thread_id: Some(parent_id.clone()),
                        hidden: true,
                        cancel_policy: CancelPolicy::Cascade,
                        snapshot_at_message_id: None,
                    },
                    binding,
                    frozen,
                },
                parent_id: parent_id.clone(),
                root_id,
                inherited: InheritedContext::default(),
            })
            .await
            .map_err(|error| error.to_string())?;
        Ok(Self {
            session_id,
            parent_id: parent_id.clone(),
            resources,
            restored: None,
            guard: worker.map(|w| Arc::clone(&w.guard)),
            claim: None,
        })
    }

    async fn restore(
        resources: Arc<dyn SessionResources>,
        worker: &BoardWorker,
        title: &str,
        binding: &SessionBinding,
        cwd: &str,
    ) -> Result<Self, String> {
        let id = &worker.thread_id;
        let mut snapshot = resources
            .load_active_snapshot(id)
            .await
            .map_err(|error| error.to_string())?;
        // The host owns the exclusive task lock across this entire read and
        // turn. A new coordinator may run in the same bound workspace, but
        // the worker keeps its original ancestry. No parent messages, tools
        // or credentials are restored from the old coordinator.
        let parent_id = snapshot
            .meta
            .parent_thread_id
            .clone()
            .ok_or("Blocked: Board worker has no parent")?;
        if &snapshot.meta.id != id
            || !snapshot.meta.hidden
            || (worker.resume && worker.original_parent_id != parent_id)
            || snapshot.meta.title.as_deref() != Some(title)
            || !matches!(&snapshot.binding, BindingState::Bound(saved) if saved == binding)
            || !matches!(snapshot.frozen, FrozenState::Present(_))
            || !snapshot.inherited.payloads.is_empty()
            || !snapshot.inherited.flags.is_empty()
        {
            return Err("Blocked: Board worker identity or workspace mismatch".into());
        }
        let original = resources
            .load_session_binding(&parent_id)
            .await
            .map_err(|error| error.to_string())?;
        if original != snapshot.binding {
            return Err("Blocked: Board worker origin binding mismatch".into());
        }
        let root = execution_root(resources.as_ref(), id, cwd).await?;
        if resources
            .is_session_closing(id)
            .await
            .map_err(|error| error.to_string())?
        {
            return Err("Blocked: Board worker session is closing".into());
        }
        // No live attempt can coexist with this OS lock. Active is left by
        // an interrupted process, including cancellation during admission.
        if snapshot.meta.agent_status.is_active() {
            resources
                .settle_terminal_without_result(id, AgentStatus::Error, WorkState::Idle)
                .await
                .map_err(|error| error.to_string())?;
        }
        // Match subagent resume for a crash between a tool call and its
        // result. Retain the raw record, but exclude it durably: on the
        // *next* retry it will no longer be the last message.
        if let Some(incomplete) = snapshot.payloads.last().filter(|payload| {
            payload
                .as_message()
                .is_some_and(crate::messages::BaseMessage::has_tool_calls)
        }) {
            let message_id = incomplete.id();
            let mut flags = snapshot.flags.remove(&message_id).unwrap_or_default();
            flags.excluded = true;
            resources
                .apply_message_projections(id, &[(message_id, flags)])
                .await
                .map_err(|error| error.to_string())?;
            snapshot.payloads.pop();
        }
        // A private Board worker's user input is the assignment. Reject
        // stale unconsumed assignments, preserving notifications in the MQ.
        let filter = peri_acp_types::session::MqFilter {
            user_input_only: true,
            kinds: vec![crate::session::queue::MessageKind::Prompt],
            ..Default::default()
        };
        for prompt in resources
            .mq_headers(id, filter)
            .await
            .map_err(|error| error.to_string())?
        {
            resources
                .mq_cancel(id, prompt.id)
                .await
                .map_err(|error| error.to_string())?;
        }
        let claim = resources
            .claim_child_resume(id, &root)
            .await
            .map_err(|error| error.to_string())?;
        Ok(Self {
            resources,
            session_id: id.clone(),
            parent_id,
            restored: Some(snapshot),
            guard: Some(Arc::clone(&worker.guard)),
            claim: Some(Arc::from(claim)),
        })
    }

    pub(super) fn bind_transcript(&mut self, session: &crate::session::Session) {
        let transcript = session.transcript();
        let mut transcript = transcript.write();
        let mut history = std::mem::take(&mut *transcript);
        if let Some(snapshot) = self.restored.take() {
            history = history.with_own_payloads(snapshot.payloads);
            history.set_flags_batch(snapshot.flags);
        }
        *transcript = history.with_persistence(self.resources.clone(), self.session_id.clone());
    }

    pub(super) fn settlement(
        &self,
        session: Arc<crate::session::Session>,
    ) -> WorkflowChildSettlement {
        WorkflowChildSettlement {
            resources: Arc::clone(&self.resources),
            thread_id: ThreadId::from(self.session_id.clone()),
            session,
            settled: false,
            guard: self.guard.clone(),
            claim: self.claim.clone(),
        }
    }
}

/// `execute` 任何退出路径上的 child 工作意图结算。
///
/// workflow child 以 `active + working` 入队初始指令；run 结束后若只关闭会话作用域，
/// 父会话每次进入都会把这个 child 当作待续跑候选。显式路径 await [`Self::settle`]，
/// 把终态与 `work_state` 交给资源侧一次提交；future 被 workflow kill / 会话关闭
/// drop 或 panic 时无法 await，由 [`Drop`] 先停掉本次 child 的后台工作再结算。
pub(super) struct WorkflowChildSettlement {
    resources: Arc<dyn SessionResources>,
    thread_id: ThreadId,
    session: Arc<crate::session::Session>,
    settled: bool,
    guard: Option<Arc<dyn Send + Sync>>,
    claim: Option<Arc<dyn ChildResumeClaim>>,
}

impl WorkflowChildSettlement {
    pub(super) async fn settle(&mut self, status: AgentStatus) {
        if self.guard.is_some() {
            park_board_session(&self.session, &self.thread_id).await;
        }
        settle_workflow_child(
            self.resources.as_ref(),
            &self.thread_id,
            status,
            self.claim.as_deref(),
        )
        .await;
        // await 期间被 drop 时保持未结算，让 Drop 兜底；正常返回后不再追加写入。
        self.settled = true;
    }
}

impl Drop for WorkflowChildSettlement {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        // 取消（kill / 调用方 drop）与 panic 都走不到显式返回；前者按取消收口，
        // 后者是执行失败。没有 runtime 时只能留下可诊断日志，不伪装已结算。
        let panicking = std::thread::panicking();
        let resources = Arc::clone(&self.resources);
        let thread_id = self.thread_id.clone();
        let session = Arc::clone(&self.session);
        let guard = self.guard.clone();
        let claim = self.claim.clone();
        // 先同步停掉模型/工具工作，再在后台任务中等 close 收敛；终态必须等
        // 后台工作停下后再写，避免把「已结束」与仍在运行的任务同时暴露。
        session.config().cancel_token.cancel();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::error!(
                session_id = self.thread_id.as_str(),
                panicking,
                "workflow child settlement skipped without an async runtime; child remains active"
            );
            return;
        };
        handle.spawn(async move {
            // close 失败只影响清理证据，不改变用户取消的终态：外部执行守卫在
            // future drop 时必然留下 uncertainty，close 因此常报 Incomplete；
            // 取消语义仍按 sync/background child 约定写 Cancelled + Stopped。
            if let Err(error) =
                crate::session::subagent::close_subagent_session_scope(session.clone()).await
            {
                tracing::warn!(
                    session_id = thread_id.as_str(),
                    %error,
                    "workflow child scope close incomplete after cancelled execution"
                );
            }
            if guard.is_some() {
                // A dropped future skips the normal loop's writer barrier.
                // Keep the task lock until the last write is acknowledged.
                if let Err(error) = crate::session::subagent::flush_session_history(&session).await {
                    tracing::error!(session_id = %thread_id, %error, "Board worker history flush failed");
                }
                park_board_session(&session, &thread_id).await;
            }
            let status = drop_terminal_status(panicking);
            settle_workflow_child(resources.as_ref(), &thread_id, status, claim.as_deref()).await;
            drop(guard);
        });
    }
}

/// A cold worker retains only durable state. Remove passive subscriptions
/// and release its MCP owner after work and required messages have drained.
async fn park_board_session(session: &crate::session::Session, id: &ThreadId) {
    let Some(host) = session.subagent_host() else {
        return;
    };
    let Some(pool) = &host.mcp_pool else { return };
    pool.park_agent_session(id);
    session.queue().close_admission();
    session.queue().await_pending_enqueues().await;
    if host
        .task_manager
        .as_ref()
        .is_some_and(|manager| manager.is_execution_idle())
        && !session.queue().has_required().await.unwrap_or(true)
    {
        if let Err(error) = pool.release_agent_session(id) {
            tracing::warn!(session_id = %id, %error, "Board worker inbox release failed");
        }
    }
}

/// Drop 路径必须结算：panic 是执行失败，其余 drop 都表达取消意图。
fn drop_terminal_status(panicking: bool) -> AgentStatus {
    if panicking {
        AgentStatus::Error
    } else {
        AgentStatus::Cancelled
    }
}

async fn settle_workflow_child(
    resources: &dyn SessionResources,
    thread_id: &ThreadId,
    status: AgentStatus,
    claim: Option<&dyn ChildResumeClaim>,
) {
    if let Some(claim) = claim {
        // The claim rolls the working intent back to its pre-run value
        // unless this turn has explicitly recorded its terminal intent.
        // This matters when a successful retry follows cancellation.
        if let Err(error) = resources
            .set_work_state(thread_id, WorkState::after_agent_terminal(status))
            .await
        {
            tracing::error!(session_id = %thread_id, %error, "Board worker terminal work state write failed");
        }
        match claim.finish_with_status(status).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(session_id = %thread_id, "Board worker lost its session claim")
            }
            Err(error) => {
                tracing::error!(session_id = %thread_id, %error, "Board worker settlement failed")
            }
        }
        return;
    }
    // 与 sync/background child 同一生命周期映射：取消保留停止意图，其余收尾回到
    // 不自动续跑；终态与 work_state 由资源侧一次提交。
    let work_state = WorkState::after_agent_terminal(status);
    if let Err(error) = resources
        .settle_terminal_without_result(thread_id, status, work_state)
        .await
    {
        // 结算失败不得吞掉：child 仍可能停在 working，必须留下可定位证据。
        tracing::error!(
            session_id = thread_id.as_str(),
            ?status,
            %work_state,
            %error,
            "workflow child terminal settlement failed"
        );
    }
}

async fn execution_root(
    resources: &dyn SessionResources,
    session_id: &ThreadId,
    cwd: &str,
) -> Result<ThreadId, String> {
    let mut root_id = session_id.clone();
    let mut seen = HashSet::new();
    loop {
        if seen.len() >= 128 || !seen.insert(root_id.clone()) {
            return Err("Blocked: workflow parent session ancestry is cyclic".into());
        }
        let ancestor = resources
            .load_session_meta(&root_id)
            .await
            .map_err(|error| error.to_string())?;
        if &root_id == session_id {
            ensure_same_execution_directory(&ancestor.cwd, cwd)?;
        }
        match ancestor.parent_thread_id {
            Some(parent) => root_id = parent,
            None => return Ok(root_id),
        }
    }
}

/// 父快照与本次 workflow 执行目录必须指向同一目录。
///
/// 与 subagent spawn 同一判定（`same_execution_directory`）：绑定恢复可能带回
/// 尾分隔符，文本差异不构成换目录；真正不同的目录仍拒绝。
fn ensure_same_execution_directory(parent_cwd: &str, cwd: &str) -> Result<(), String> {
    if peri_acp_types::workspace::same_execution_directory(Path::new(parent_cwd), Path::new(cwd)) {
        Ok(())
    } else {
        Err("Blocked: workflow execution workspace differs from parent".into())
    }
}

#[cfg(test)]
mod tests {
    use crate::agent::workflow::agent::execution::drop_terminal_status;
    use crate::agent::workflow::agent::execution::ensure_same_execution_directory;
    use peri_acp_types::thread::AgentStatus;

    #[test]
    fn drop_settles_cancelled_unless_panicking() {
        assert_eq!(drop_terminal_status(false), AgentStatus::Cancelled);
        assert_eq!(drop_terminal_status(true), AgentStatus::Error);
    }

    #[test]
    fn workflow_guard_accepts_same_directory_text_variants() {
        assert!(ensure_same_execution_directory("/a/workspace", "/a/workspace/").is_ok());
        assert!(ensure_same_execution_directory("/a/workspace/", "/a/workspace").is_ok());
        assert!(ensure_same_execution_directory("/a/workspace", "/a/./workspace").is_ok());
    }

    #[test]
    fn workflow_guard_rejects_different_directory() {
        for other in ["/a/workspace/sub", "/a/other", "/a/workspace/../other"] {
            assert_eq!(
                ensure_same_execution_directory("/a/workspace", other),
                Err("Blocked: workflow execution workspace differs from parent".into())
            );
        }
    }
}
