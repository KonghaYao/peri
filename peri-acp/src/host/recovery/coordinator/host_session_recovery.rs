//! Implementation of the APIs re-exported by the parent module.

use super::interrupted;
use super::reminder;
use super::runtime_binding;
use super::scope;
use super::session_lifecycle;
use super::AcpError;
use super::AcpServerConfig;
use super::Arc;
use super::ContinuationRequest;
use super::DashMap;
use super::HashMap;
use super::MessageQueue;
use super::Mutex;
use super::PeripheralTasks;
use super::RecoveryCandidate;
use super::RecoveryError;
use super::RecoveryErrorKind;
use super::RecoveryFailure;
use super::RecoveryReport;
use super::RecoveryScope;
use super::RecoverySkip;
use super::RecoverySkipReason;
use super::RestorePublication;
use super::SessionManager;
use super::SessionRecovery;
use super::SessionResources;
use super::SharedSessions;
use super::ThreadId;
use super::ThreadMeta;
use super::WorkState;
#[cfg(test)]
use super::{admission_gate, tree_query_probe};
use peri_acp_types::session_resources::SessionResourceErrorKind;

/// 根 thread 的恢复协调器；构造一次，由 `ServerLoop` 跨请求复用。
pub(crate) struct HostSessionRecovery {
    pub(super) resources: Arc<dyn SessionResources>,
    pub(super) manager: SessionManager,
    pub(super) sessions: SharedSessions,
    pub(in crate::host::recovery) cfg: Arc<AcpServerConfig>,
    pub(super) cont_tx: Arc<tokio::sync::mpsc::UnboundedSender<ContinuationRequest>>,
    /// 正在准备的根 → 该根的串行锁；并发进入在同一把锁上排队。
    ///
    /// 注册表本身也加锁：移除判定必须与「取锁 + 克隆」线性化，否则清点后被
    /// 新进入者克隆再删表，顺序会退化成两把并行的锁。
    pub(super) in_flight: parking_lot::Mutex<HashMap<ThreadId, Arc<Mutex<()>>>>,
    /// 已接纳提醒的 thread：进程内唯一防重复事实（需要覆盖 `discard` 后的复用）。
    pub(super) admitted: DashMap<ThreadId, AdmittedRecovery>,
}

/// 一次准入的生命周期：提醒已入队（`Prepared`）与执行已放行（`Launched`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdmissionPhase {
    Prepared,
    Launched,
}

/// 启动门的快照：响应发出后再复核同一代次与同一打开态。
#[derive(Debug, Clone)]
pub(super) struct AdmittedRecovery {
    pub(super) generation: u64,
    pub(super) session_id: String,
    pub(super) phase: AdmissionPhase,
}

/// 一次生命周期快照；拿到即释放 `sessions` 锁。
#[derive(Clone, Copy)]
pub(super) struct LifecycleSnapshot {
    pub(super) generation: u64,
    pub(super) closing: bool,
    pub(super) turn_active: bool,
}

/// 单个 thread 的准备结论（根与冷 child 共用）。
pub(super) enum ThreadOutcome {
    Reused,
    /// 已接纳提醒；携带按该 thread 直接 owner 查询到的外围任务事实与本代次准入。
    Injected {
        peripheral_tasks: PeripheralTasks,
        admission: AdmittedRecovery,
    },
    Skipped(RecoverySkipReason),
    Failed(RecoveryFailure),
}

/// 一次 `enter` 的结果与它实际写入的准入快照。
///
/// `discard` 必须按这份快照匹配，不能只凭 thread id 猜测：并发进入可能已经写下
/// 更新代次的准入，旧响应失败不得把它删掉。
#[derive(Debug)]
pub(crate) struct EnteredRecovery {
    pub(crate) report: RecoveryReport,
    pub(super) admissions: Vec<(ThreadId, AdmittedRecovery)>,
}

/// 恢复准入使用的工作意图：终态 thread 的 `working` 只是旧执行没写收尾，不是待继续。
///
/// 终态由领域结果提交（`Done`/`Cancelled`/`Error`），恢复只续跑仍 `Active` 的崩溃执行。
pub(super) fn effective_work_state(meta: &ThreadMeta) -> WorkState {
    if meta.agent_status.is_terminal() {
        WorkState::Idle
    } else {
        meta.work_state
    }
}

/// 恢复 child 的投递目标校验：缺失、越界或装配期间变化都不得继续。
///
/// `expected` 来自 `prepare` 按根树的解析：`None` 表示目标缺失或不在根树内。
/// 目标在装配前后各校验一次；同一函数保证两次判定口径一致。
pub(super) fn child_target(
    thread: &ThreadId,
    meta: &ThreadMeta,
    expected: Option<&ThreadId>,
) -> Result<ThreadId, RecoveryFailure> {
    match peri_acp_types::thread::completion_target(meta.config.as_deref()) {
        Ok(target) if Some(&target) == expected => Ok(target),
        Ok(_) => Err(RecoveryFailure {
            thread_id: thread.clone(),
            kind: RecoveryErrorKind::Unavailable,
            detail: "child completion target is missing, outside the root tree, or changed during recovery".into(),
        }),
        Err(detail) => Err(RecoveryFailure {
            thread_id: thread.clone(),
            kind: RecoveryErrorKind::Unavailable,
            detail: detail.to_string(),
        }),
    }
}

impl HostSessionRecovery {
    pub(crate) fn new(
        resources: Arc<dyn SessionResources>,
        manager: SessionManager,
        sessions: SharedSessions,
        cfg: Arc<AcpServerConfig>,
        cont_tx: Arc<tokio::sync::mpsc::UnboundedSender<ContinuationRequest>>,
    ) -> Self {
        Self {
            resources,
            manager,
            sessions,
            cfg,
            cont_tx,
            in_flight: parking_lot::Mutex::new(HashMap::new()),
            admitted: DashMap::new(),
        }
    }

    /// 响应未能发出时丢弃本次启动资格：提醒留在 MQ，下一次进入可采纳并重新启动。
    ///
    /// 只移除本次 `enter` 自己写入、且仍是 `Prepared` 的准入：`Launched` 已有本进程
    /// 执行证据，更新代次留下的准入也不能因旧报告被删。
    pub(crate) fn discard(&self, entered: &EnteredRecovery) {
        for (thread_id, admission) in &entered.admissions {
            self.admitted.remove_if(thread_id, |_, entry| {
                entry.generation == admission.generation
                    && entry.session_id == admission.session_id
                    && entry.phase == AdmissionPhase::Prepared
            });
        }
    }

    pub(super) async fn load_scope(
        &self,
        thread_id: &ThreadId,
    ) -> Result<RecoveryScope, RecoveryError> {
        self.resources
            .load_recovery_scope(thread_id)
            .await
            .map_err(|error| RecoveryError::from(error).with_thread(thread_id))
    }

    pub(super) async fn prepare(
        &self,
        scope: RecoveryScope,
        entered: &ThreadId,
    ) -> Result<EnteredRecovery, RecoveryError> {
        let mut partition = scope::partition(scope);
        let root = partition.root_thread_id.clone();
        // 只有 working child 需要从整树解析实际 completion target；root-only/idle
        // 进入不为一个空 child partition 支付整树查询。
        if !partition.children.is_empty() {
            #[cfg(test)]
            tree_query_probe::record(&root);
            let tree = self
                .resources
                .list_session_tree(&root)
                .await
                .map_err(RecoveryError::from)?;
            // Retired private workers have no executable recovery route.
            let managed: std::collections::HashSet<_> = tree
                .iter()
                .filter(|meta| crate::host::prepared::retired_private_worker(meta))
                .map(|meta| &meta.id)
                .collect();
            partition
                .children
                .retain(|child| !managed.contains(&child.thread_id));
            // 范围仍来自历史父链；任务提醒与运行登记使用当前结果接收关系。
            for child in &mut partition.children {
                child.parent_thread_id = tree
                    .iter()
                    .find(|meta| meta.id == child.thread_id)
                    .and_then(|meta| {
                        peri_acp_types::thread::completion_target(meta.config.as_deref()).ok()
                    })
                    .filter(|target| tree.iter().any(|meta| meta.id == *target));
            }
        }
        let entered_is_root = root == *entered;
        let mut report = RecoveryReport {
            root_thread_id: root.clone(),
            entered_thread_id: entered.clone(),
            ..Default::default()
        };
        let mut admissions = Vec::new();

        match partition.root {
            None => report.skipped.push(RecoverySkip {
                thread_id: root.clone(),
                reason: RecoverySkipReason::Idle,
            }),
            Some(_) => match self.prepare_root(&partition, entered_is_root).await? {
                ThreadOutcome::Reused => report.reused.push(root.clone()),
                ThreadOutcome::Injected {
                    peripheral_tasks,
                    admission,
                } => {
                    report.peripheral_tasks = peripheral_tasks;
                    report.recovered.push(root.clone());
                    admissions.push((root.clone(), admission));
                }
                ThreadOutcome::Skipped(reason) => report.skipped.push(RecoverySkip {
                    thread_id: root.clone(),
                    reason,
                }),
                ThreadOutcome::Failed(failure) => report.failures.push(failure),
            },
        }

        // 逐 child 复核：已有运行实例的连接现有运行；冷 child 按 `session/resume` 同一
        // 装配路径取得独立运行实例后自行接纳提醒——父级不是收件人，也不启动父级模型。
        // 外围任务按各 child 自己的直接 owner 查询，只写进它自己的提醒。
        let cycles = partition.cyclic_recipients();
        for child in &partition.children {
            if cycles.contains(&child.thread_id)
                && !self.manager.thread_has_runtime(&child.thread_id)
            {
                report.failures.push(RecoveryFailure {
                    thread_id: child.thread_id.clone(),
                    kind: RecoveryErrorKind::Unavailable,
                    detail: "child completion target forms a cycle in the recovery scope".into(),
                });
                continue;
            }
            match self.prepare_child(&partition, child).await {
                ThreadOutcome::Reused => report.reused.push(child.thread_id.clone()),
                ThreadOutcome::Injected { admission, .. } => {
                    report.recovered.push(child.thread_id.clone());
                    admissions.push((child.thread_id.clone(), admission));
                }
                ThreadOutcome::Skipped(reason) => report.skipped.push(RecoverySkip {
                    thread_id: child.thread_id.clone(),
                    reason,
                }),
                // 保留逐项失败诊断；load/resume 仍返回其余成功结果。
                ThreadOutcome::Failed(failure) => {
                    tracing::warn!(
                        thread_id = %failure.thread_id,
                        kind = failure.kind.as_str(),
                        detail = %failure.detail,
                        "recovery: child preparation failed"
                    );
                    report.failures.push(failure);
                }
            }
        }

        self.record_failure_notice(entered, &report).await;
        Ok(EnteredRecovery { report, admissions })
    }

    pub(super) async fn prepare_root(
        &self,
        partition: &scope::RecoveryPartition,
        entered_is_root: bool,
    ) -> Result<ThreadOutcome, RecoveryError> {
        let root = &partition.root_thread_id;
        // 范围读取与复核之间可能已被收尾：只信刚读到的工作意图。
        let meta = match self.resources.load_session_meta(root).await {
            Ok(meta) => meta,
            Err(error) if entered_is_root => {
                return Err(RecoveryError::from(error).with_thread(root));
            }
            Err(error) => {
                return Ok(ThreadOutcome::Failed(RecoveryFailure {
                    thread_id: root.clone(),
                    kind: RecoveryErrorKind::Unavailable,
                    detail: error.to_string(),
                }));
            }
        };
        if effective_work_state(&meta) != WorkState::Working {
            return Ok(ThreadOutcome::Skipped(RecoverySkipReason::Idle));
        }

        // 根运行实例 = 本进程里的 Host 状态；没有会话记录就无法启动模型。
        let Some(session_id) = self.manager.session_id_for_thread(root) else {
            return Ok(ThreadOutcome::Failed(RecoveryFailure {
                thread_id: root.clone(),
                kind: RecoveryErrorKind::Unavailable,
                detail: "root session is not live in this process".to_owned(),
            }));
        };
        self.admit_thread(
            root,
            root,
            &session_id,
            &partition.direct_children_of(root),
            None,
            entered_is_root,
        )
        .await
    }

    /// 冷 child：没有本进程实例时按 `session/resume` 同一路径装配，再按同一套复核
    /// 接纳它自己的提醒。父级只提供收件地址，绝不因 child 恢复而启动父级模型。
    ///
    /// 投递目标在装配前先校验：装配会加载全量有效历史并发布运行实例，缺目标或
    /// 越界的 child 不能为此付费。装配后复核仍保留，用于装配窗口内的目标变化；
    /// 本次冷装配最终被跳过或失败时回收发布，不留下 sessions / manager 幽灵。
    /// 装配与接纳的失败都只记日志并按 Skip 报告，不失败请求（设计 §4.2）。
    pub(super) async fn prepare_child(
        &self,
        partition: &scope::RecoveryPartition,
        child: &RecoveryCandidate,
    ) -> ThreadOutcome {
        let thread = &child.thread_id;
        // 父 turn 内的子 agent 已有执行登记：连接现有实例；若它是恢复 child 且
        // 实际接收会话此时已 live，则补做 adoption（不启动新执行）。
        if self.manager.thread_has_runtime(thread) {
            self.adopt_live(thread).await;
            return ThreadOutcome::Reused;
        }
        let meta = match self.resources.load_session_meta(thread).await {
            Ok(meta) => meta,
            Err(error) => {
                tracing::warn!(thread_id = %thread, %error, "recovery: child meta read failed");
                return ThreadOutcome::Skipped(RecoverySkipReason::AssemblyFailed);
            }
        };
        match effective_work_state(&meta) {
            WorkState::Working => {}
            WorkState::Idle => return ThreadOutcome::Skipped(RecoverySkipReason::Idle),
            WorkState::Stopped => return ThreadOutcome::Skipped(RecoverySkipReason::Stopped),
        }
        if let Err(failure) = child_target(thread, &meta, child.parent_thread_id.as_ref()) {
            return ThreadOutcome::Failed(failure);
        }

        let mut publication = None;
        let mut session_id = self.manager.session_id_for_thread(thread);
        if session_id.is_none() {
            // 失败也可能是并发装配刚完成：以现场实例再判一次，仍没有才算装配失败。
            match self.assemble_child_session(thread).await {
                Ok(published) => publication = published,
                Err(error) => {
                    tracing::warn!(
                        thread_id = %thread,
                        code = error.code,
                        error = %error.message,
                        "recovery: cold child session assembly failed"
                    );
                }
            }
            session_id = self.manager.session_id_for_thread(thread);
        }
        let Some(session_id) = session_id else {
            // 装配失败或并发冲突：失败路径已在装配内部排空候选环境，没有可回收的发布。
            return ThreadOutcome::Skipped(RecoverySkipReason::AssemblyFailed);
        };

        #[cfg(test)]
        admission_gate::wait(
            thread.as_str(),
            admission_gate::PausePoint::AfterColdAssembly,
        )
        .await;

        // 装配是异步准备：结束前可能已被收尾、停止或改挂父链，只信最终提交的意图。
        let current = match self.resources.load_session_meta(thread).await {
            Ok(meta) => meta,
            Err(error) => {
                tracing::warn!(thread_id = %thread, %error, "recovery: child meta re-read failed");
                return self
                    .reject_cold_child(
                        publication,
                        ThreadOutcome::Skipped(RecoverySkipReason::AssemblyFailed),
                    )
                    .await;
            }
        };
        match effective_work_state(&current) {
            WorkState::Working => {}
            WorkState::Idle => {
                return self
                    .reject_cold_child(
                        publication,
                        ThreadOutcome::Skipped(RecoverySkipReason::Idle),
                    )
                    .await;
            }
            WorkState::Stopped => {
                return self
                    .reject_cold_child(
                        publication,
                        ThreadOutcome::Skipped(RecoverySkipReason::Stopped),
                    )
                    .await;
            }
        }
        let parent = match child_target(thread, &current, child.parent_thread_id.as_ref()) {
            Ok(parent) => parent,
            Err(failure) => {
                return self
                    .reject_cold_child(publication, ThreadOutcome::Failed(failure))
                    .await;
            }
        };
        let direct_children = partition.direct_children_of(thread);
        let outcome = match self
            .admit_thread(
                &partition.root_thread_id,
                thread,
                &session_id,
                &direct_children,
                Some(parent),
                false,
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::warn!(thread_id = %thread, %error, "recovery: child admission failed");
                ThreadOutcome::Skipped(RecoverySkipReason::AssemblyFailed)
            }
        };
        match outcome {
            // 已接纳并放行，或已有执行复用本实例：保留本次装配。
            ThreadOutcome::Injected { .. } | ThreadOutcome::Reused => {
                if let Some(publication) = publication.as_ref() {
                    self.record_recovered_child(&partition.root_thread_id, publication)
                        .await;
                }
                outcome
            }
            // 本次冷装配最终不能续跑：回收发布，避免 manager-only 残留。
            other => self.reject_cold_child(publication, other).await,
        }
    }

    /// 记录本次恢复冷装配的 child：客户端没有与它绑定的会话，父树删除时由宿主代收。
    ///
    /// 记录带发布代次；实例被替换或经显式 load 推进代次后，记录不再代表它。
    async fn record_recovered_child(&self, root: &ThreadId, publication: &RestorePublication) {
        #[cfg(test)]
        admission_gate::wait(
            publication.session_id.as_str(),
            admission_gate::PausePoint::BeforeRecordRecoveredChild,
        )
        .await;
        {
            let states = self.sessions.lock().await;
            if !states
                .get(&publication.session_id)
                .is_some_and(|state| state.session_generation == publication.session_generation)
            {
                return;
            }
            self.manager.record_recovered_child(
                &publication.session_id,
                root,
                publication.session_generation,
            );
        }
        // 父树删除成功后持久行已整树消失，删除流程只快照它完成前登记的 child。
        // 本次发布若晚于该快照，只能由恢复方复查持久树并自行收口。
        let tree_deleted = matches!(
            self.resources.load_session_meta(root).await,
            Err(error) if matches!(error.kind(), SessionResourceErrorKind::NotFound)
        );
        if !tree_deleted {
            return;
        }
        let settled = session_lifecycle::reclaim_orphan_recovered_child(
            self.cfg.as_ref(),
            &self.sessions,
            &publication.session_id,
            publication.session_generation,
        )
        .await;
        if !settled {
            tracing::warn!(
                session_id = %publication.session_id,
                "recovery: orphan child reclaim incomplete after parent tree delete"
            );
        }
    }

    /// 拒绝本次冷装配：只回收尚无 turn 占用的本次发布。
    ///
    /// 回滚在同一次 `SharedSessions` 锁内复核 generation 与 `cancel_token`：准入等待
    /// 期间若有 prompt/continuation 取得该会话，实例归执行方，这里放弃删除。旧代次
    /// 或他人实例同样不受影响。
    pub(super) async fn reject_cold_child(
        &self,
        publication: Option<RestorePublication>,
        outcome: ThreadOutcome,
    ) -> ThreadOutcome {
        let Some(publication) = publication else {
            return outcome;
        };
        if let Err(error) = session_lifecycle::rollback_unused_restore_publication(
            self.cfg.as_ref(),
            &self.sessions,
            &publication,
        )
        .await
        {
            tracing::warn!(
                session_id = %publication.session_id,
                error = %error.message,
                "recovery: cold child session rollback incomplete"
            );
        }
        outcome
    }

    /// 冷 child 的运行实例：与 `session/resume` 同一条装配路径（不发会话响应）。
    pub(super) async fn assemble_child_session(
        &self,
        thread: &ThreadId,
    ) -> Result<Option<RestorePublication>, AcpError> {
        crate::host::requests::session_lifecycle::assemble_for_recovery(
            self.cfg.as_ref(),
            &self.sessions,
            thread.as_str(),
        )
        .await
    }

    /// 逐项失败的诊断提醒：只记日志与 Tui/Automation 受众，不失败请求、不唤醒执行。
    pub(super) async fn record_failure_notice(&self, entered: &ThreadId, report: &RecoveryReport) {
        if report.failures.is_empty() {
            return;
        }
        tracing::warn!(
            root_thread_id = %report.root_thread_id,
            failures = report.failures.len(),
            "session recovery partially failed"
        );
        let Ok(notice) = reminder::failure_notice(&report.root_thread_id, &report.failures) else {
            return;
        };
        let message = peri_acp_types::session::QueuedMessage::system_reminder(
            peri_acp_types::session::MessageKind::Info,
            peri_acp_types::session::MessageSource::SystemInjected,
            notice,
        );
        if let Err(error) = self.queue_for(entered).enqueue(message).await {
            tracing::warn!(%error, "session recovery failure notice was not admitted");
        }
    }

    /// 根 thread 的 MQ：优先复用会话已有的门面（唤醒与监听共用），否则绑定同一 thread。
    pub(super) fn queue_for(&self, thread_id: &ThreadId) -> MessageQueue {
        self.manager
            .session_id_for_thread(thread_id)
            .and_then(|session_id| self.manager.v2_queue_for(&session_id))
            .unwrap_or_else(|| MessageQueue::bind(Arc::clone(&self.resources), thread_id.clone()))
    }

    pub(super) async fn lifecycle(&self, session_id: &str) -> Option<LifecycleSnapshot> {
        let sessions = self.sessions.lock().await;
        sessions.get(session_id).map(|state| LifecycleSnapshot {
            generation: state.session_generation,
            closing: state.closing,
            turn_active: state.cancel_token.is_some(),
        })
    }

    /// 实际接收会话之后进入时，为已在运行的恢复 child 补登记父任务/取消关系。
    pub(super) async fn adopt_live(&self, thread: &ThreadId) {
        let Some(session_id) = self.manager.session_id_for_thread(thread) else {
            return;
        };
        runtime_binding::adopt_recovered_child(self.cfg.as_ref(), &self.sessions, &session_id)
            .await;
    }

    pub(super) fn gate_for(&self, root: &ThreadId) -> Arc<Mutex<()>> {
        self.in_flight
            .lock()
            .entry(root.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// 只移除已无等待者的锁：map + 本地各一份时才算独占。
    ///
    /// 等待者仍持有 Arc 时删表，下一次进入会新建另一把锁并并行执行。
    /// 判定与 [`Self::gate_for`] 共用注册表锁，避免清点后又被新进入者克隆。
    pub(super) fn release_gate(&self, root: &ThreadId, gate: &Arc<Mutex<()>>) {
        let mut in_flight = self.in_flight.lock();
        let Some(entry) = in_flight.get(root) else {
            return;
        };
        let exclusive = Arc::strong_count(entry) == 2 && Arc::ptr_eq(entry, gate);
        if exclusive {
            in_flight.remove(root);
        }
    }

    #[cfg(test)]
    pub(crate) fn install_tree_query_probe(root: &ThreadId) {
        tree_query_probe::install(root);
    }

    #[cfg(test)]
    pub(crate) fn take_tree_query_count(root: &ThreadId) -> usize {
        tree_query_probe::take(root)
    }

    #[cfg(test)]
    pub(crate) fn in_flight_gate(&self, root: &ThreadId) -> Option<Arc<Mutex<()>>> {
        self.in_flight.lock().get(root).cloned()
    }

    #[cfg(test)]
    pub(crate) fn in_flight_gate_count(&self, root: &ThreadId) -> usize {
        self.in_flight.lock().get(root).map_or(0, Arc::strong_count)
    }
}

#[async_trait::async_trait]
impl SessionRecovery for HostSessionRecovery {
    async fn enter(&self, thread_id: &ThreadId) -> Result<RecoveryReport, RecoveryError> {
        self.enter_prepared(thread_id)
            .await
            .map(|entered| entered.report)
    }
}

impl HostSessionRecovery {
    /// 与 trait [`SessionRecovery::enter`] 同一流程，额外返回本次写入的准入快照：
    /// 响应失败时 `discard` 必须按这份快照匹配，不能删除其他并发进入的准入。
    pub(crate) async fn enter_prepared(
        &self,
        thread_id: &ThreadId,
    ) -> Result<EnteredRecovery, RecoveryError> {
        // 先解析根，再按根串行：同一根下不同 thread 的并发进入必须合并。
        let initial = self.load_scope(thread_id).await?;
        let root = initial.root_thread_id.clone();
        let gate = self.gate_for(&root);
        let guard = gate.lock().await;
        #[cfg(test)]
        admission_gate::wait(root.as_str(), admission_gate::PausePoint::InsideGate).await;
        // 进入根时先收敛遗留 Active 的 child（非根、非活实例、close 已结清）：
        // 这是显式进入的副作用，不续跑、不注提醒；必须在权威范围重读之前完成。
        if root == *thread_id {
            interrupted::settle_interrupted_children(
                &self.resources,
                &self.manager,
                &self.sessions,
                &root,
            )
            .await;
        }
        // 持锁重读：等待期间另一次进入可能已完成注入或启动。
        let prepared = match self.load_scope(thread_id).await {
            Ok(scope) => self.prepare(scope, thread_id).await,
            Err(error) => Err(error),
        };
        drop(guard);
        self.release_gate(&root, &gate);
        prepared
    }
}
