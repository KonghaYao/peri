//! Mock session resources.

use super::{
    async_trait, AgentStatus, Arc, AtomicBool, AtomicUsize, ChildResumeClaim, HashMap, HashSet,
    InheritedContext, MessageFlags, MessageId, Mutex, NewSessionMeta, Ordering, PersistedPayload,
    SessionBinding, SessionResourceError, SessionResourceErrorKind, SessionResourceResult,
    ThreadId, ThreadMeta, WorkState, SESSION_BINDING_VERSION,
};

/// 阶段门：在 store 行为内部暂停，供「取消/丢弃发生在调用中途」的用例观察时序。
///
/// `entered` 在进入临界点后立刻发信号；`release` 由用例放行；等待期间 future 被丢弃时
/// `dropped` 置位——用例据此区分「调用方未来被取消」与「调用已结清」。
pub(crate) struct ResumeLoadGate {
    pub(crate) entered: tokio::sync::oneshot::Sender<()>,
    pub(crate) release: tokio::sync::oneshot::Receiver<()>,
    pub(crate) dropped: Arc<AtomicBool>,
}

impl ResumeLoadGate {
    pub(crate) async fn wait(self) {
        struct DropProbe(Arc<AtomicBool>);
        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _probe = DropProbe(self.dropped);
        let _ = self.entered.send(());
        let _ = self.release.await;
    }
}

/// MQ 入队故障注入：模拟「写入结果未知」的两种终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MqEnqueueUncertainty {
    /// 行已写入，但调用方收到 `PersistenceUncertain`。
    AfterWrite,
    /// 行未写入，调用方收到 `PersistenceUncertain`。
    WithoutWrite,
}

/// 一次性 MQ 入队故障：先放行 `skip` 次入队，再按 [`MqEnqueueUncertainty`] 返回未知结果。
#[derive(Debug, Clone, Copy)]
pub(super) struct MqEnqueueFault {
    pub(super) skip: usize,
    pub(super) uncertainty: MqEnqueueUncertainty,
}

/// 故障注入与观察计数（只针对被测试的行为）。
#[derive(Default)]
pub(super) struct Injection {
    pub(super) fail_compaction: bool,
    pub(super) uncertain_compaction: bool,
    pub(super) append_calls: usize,
    pub(super) compaction_calls: usize,
    pub(super) rewind_calls: usize,
}

/// 单条会话的独立数据区。
///
/// 替身也按会话隔离：不同 thread 的 payload/flags/inherited/frozen/binding 互不影响，
/// 「未登记 id」在 trait 方法上按 `NotFound` 回答（真实门面语义），在夹具便利方法上
/// 按「空区」回答（见文件末尾 `便利方法` 一节的分工说明）。
#[derive(Default)]
pub(super) struct Region {
    /// `None` 表示该 id 只有数据、没有 metadata 记录（夹具写入即登记时补齐）。
    pub(super) meta: Option<ThreadMeta>,
    pub(super) payloads: Vec<PersistedPayload>,
    pub(super) flags: HashMap<MessageId, MessageFlags>,
    pub(super) inherited: InheritedContext,
    /// `None` = `FrozenState::LegacyAbsent`（legacy 会话没有快照）。
    pub(super) frozen: Option<String>,
    /// `None` = 无绑定（`BindingState::Missing`，legacy / 外来登记）。
    pub(super) binding: Option<SessionBinding>,
}

/// 夹具用默认绑定：`create_bound_thread` / `register_bound_session` 之外的 id 一律无绑定。
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn fixture_binding(cwd: &str) -> SessionBinding {
    SessionBinding {
        schema_version: SESSION_BINDING_VERSION,
        revision: 1,
        project_id: peri_acp_types::workspace::ProjectId::new(),
        workspace_id: peri_acp_types::workspace::WorkspaceId::new(),
        cwd_relative_to_workspace: std::path::PathBuf::from(cwd),
    }
}

/// 夹具用默认 frozen 快照字节（版本化 envelope 由 ACP 拥有，替身只搬运字节）。
pub(super) fn fixture_frozen() -> String {
    "{\"version\":1,\"fixture\":true}".to_owned()
}

/// 只有数据、没有 meta 记录的 id 的默认 meta（写入即登记的替身里不会出现「无 meta」）。
pub(super) fn default_meta_for(id: &ThreadId) -> ThreadMeta {
    let mut meta = ThreadMeta::new_at("/test", peri_time::now_wall());
    meta.id = id.clone();
    meta
}

/// 由 `NewSessionMeta` 构造替身登记的 `ThreadMeta`（隐藏标记保留调用方意图）。
pub(super) fn child_meta(id: &ThreadId, meta: &NewSessionMeta, hidden: bool) -> ThreadMeta {
    let mut thread = ThreadMeta::new_at(&meta.cwd, peri_time::now_wall());
    thread.id = id.clone();
    thread.title = meta.title.clone();
    thread.parent_thread_id = meta.parent_thread_id.clone();
    thread.snapshot_at_message_id = meta
        .snapshot_at_message_id
        .map(|id| id.as_uuid().to_string());
    thread.hidden = meta.hidden && hidden;
    thread.cancel_policy = meta.cancel_policy;
    thread
}

/// 进程内认领世代：区分「本次认领」与后续新认领。
///
/// 与资源实现同构：持久状态无法表达归属，新 run 的 `Active + Working` 与旧认领
/// 的中间态完全相同，只能靠世代判断旧补偿是否还有资格。
#[derive(Default)]
pub(super) struct ClaimLedger {
    pub(super) next: u64,
    pub(super) current: HashMap<ThreadId, u64>,
}

pub(crate) struct MockSessionResources {
    /// 每个会话 id 的独立数据区：测试替身也按会话隔离（不同 thread 不串扰）。
    ///
    /// `Arc` 共享给认领 handle：`mark_running` 等写入在 trait 方法返回后仍要落回同一份事实。
    pub(super) regions: Arc<Mutex<HashMap<ThreadId, Region>>>,
    pub(super) closing: Mutex<HashSet<ThreadId>>,
    /// 登记顺序（`threads()` 断言用；HashMap 无序）。
    pub(super) order: Mutex<Vec<ThreadId>>,
    pub(super) injection: Mutex<Injection>,
    /// 每条 payload 是否允许写入：`false` 时 append 真实失败（模拟后端拒绝）。
    pub(super) writable: bool,
    /// 状态**变更**序列（同值重复写不记录）：断言「是否残留 active」用。
    ///
    /// 只记录变更与真实 `threads.agent_status` 语义一致——恢复成认领前的值本身是
    /// 一次真实变更，重复写同一个值是 no-op。
    pub(super) statuses: Arc<Mutex<Vec<(ThreadId, AgentStatus)>>>,
    pub(crate) status_changed: Arc<tokio::sync::Notify>,
    pub(crate) load_gate: Mutex<Option<ResumeLoadGate>>,
    pub(crate) append_gate: Mutex<Option<ResumeLoadGate>>,
    pub(crate) inherited_load_gate: Mutex<Option<ResumeLoadGate>>,
    pub(crate) flags_load_gate: Mutex<Option<ResumeLoadGate>>,
    pub(crate) active_write_gate: Mutex<Option<ResumeLoadGate>>,
    pub(crate) working_write_gate: Mutex<Option<ResumeLoadGate>>,
    /// 在保存 child 前会合，确保并发创建时各自的快照确实同时存活。
    pub(crate) child_save_barrier: Mutex<Option<Arc<tokio::sync::Barrier>>>,
    pub(crate) fail_working_write: AtomicBool,
    /// 交接提醒的持久化门：让用例在「flush 已成功、提醒尚未写入」之间观察。
    pub(crate) reminder_append_gate: Mutex<Option<ResumeLoadGate>>,
    pub(crate) archive_probe_gate: Mutex<Option<ResumeLoadGate>>,
    /// 认领事实：`claim_child_resume` 成功返回后置位，结清时复位。
    ///
    /// 阶段门（[`ResumeLoadGate`]）只在**认领后**的快照读取生效：resume 的第一次读取是
    /// 认领前的绑定分类，认领后才是 history 装载——用例的门语义按后者定义。
    pub(super) claimed: Arc<AtomicBool>,
    /// 进程内认领世代：新认领覆盖旧值，旧 handle 随即失去补偿资格。
    pub(super) claim_ledger: Arc<Mutex<ClaimLedger>>,
    /// 快照读取故障注入：在第 N 次 `load_session_snapshot`（1-based）返回 Err，0 = 关闭。
    ///
    /// resume 路径有两次快照读取（认领前的绑定分类、认领后的 history 装载），用例据此
    /// 选择「失败发生在哪一次」——置 1 表示绑定读取即失败，置 2 表示认领后装载失败。
    pub(crate) fail_snapshot_at: AtomicUsize,
    /// 已发生的快照读取次数（配合 `fail_snapshot_at` 定位第 N 次）。
    pub(super) snapshot_reads: AtomicUsize,
    /// 只读能力面：置位后 `inspect_availability` 报告 [`DataCapabilities::HistoryReadOnly`]，
    /// 且所有 mutation 在副作用前返回 `Unsupported`（契约要求，不是「静默 no-op」）。
    pub(super) history_read_only: AtomicBool,
    /// 单次 compaction 成功写入替身数据区后、返回前触发（测试精确取消时序用）。
    pub(super) compaction_applied_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// MQ 行事实：替身也必须提供持久收件箱，Receive 才能像生产路径一样原子移交。
    ///
    /// 提交后的载荷同步写回本区 `payloads`，让 `load_session_history` 与 MQ 看到同一份事实。
    pub(super) mq: peri_acp_types::session::InMemoryMqStore,
    /// 故障注入：置位后所有 MQ 入队返回内部错误（验证启动路径不得吞掉接纳失败）。
    pub(super) mq_enqueue_failure: AtomicBool,
    /// 故障注入：下一次 MQ 入队按 [`MqEnqueueFault`] 返回「结果未知」（一次性）。
    pub(super) mq_enqueue_uncertainty: Mutex<Option<MqEnqueueFault>>,
    /// 入队写门：`mq_enqueue` 在独立任务里等门放行后才提交，模拟远端「请求已受理、
    /// 响应未返回」——调用方取消不会撤销这次写。
    pub(crate) mq_enqueue_gate: Mutex<Option<ResumeLoadGate>>,
    /// 故障注入：置位后历史查询返回内部错误（验证 `Unknown` 不得被当作不存在）。
    pub(super) mq_history_failure: AtomicBool,
    /// 故障注入：剩余多少次 MQ 查询返回内部错误（验证查询失败不清理运行期状态）。
    pub(super) mq_query_failures: AtomicUsize,
    /// 失败补偿的撤回门：`mq_cancel` 进入后暂停，用例可在撤回进行中取消调用方。
    pub(crate) mq_cancel_gate: Mutex<Option<ResumeLoadGate>>,
    /// 故障注入：剩余多少次 `mq_cancel` 返回「提交未知」（验证撤回未确认时不回滚）。
    pub(crate) mq_cancel_failures: AtomicUsize,
    /// 每次 `mq_cancel` 的入参；用于断言补偿只撤回本次 prompt 且只撤回一次。
    pub(crate) mq_cancel_ids: Mutex<Vec<MessageId>>,
    /// 故障注入：剩余多少次终态结算在写入前返回错误（验证同身份重试）。
    pub(super) finalize_failures: AtomicUsize,
    /// 已发生的终态结算次数（含注入失败）。
    pub(super) finalize_attempts: AtomicUsize,
    /// 每次 `finalize_child_terminal` 收到的结果消息身份（含注入失败的重试）。
    pub(super) finalize_message_ids: Mutex<Vec<MessageId>>,
    /// 已发生的状态写入次数（含同值去重前的调用），用于断言唯一写入者。
    pub(super) status_writes: AtomicUsize,
    /// 模拟远端 `active` 守卫：仅 child 仍 active 时允许 finalize。
    pub(super) finalize_requires_active: AtomicBool,
    /// 故障注入：剩余多少次无结果终态写入在写完工作意图、写状态前失败。
    pub(super) terminal_status_failures: AtomicUsize,
    /// `enqueued_at` 生成器：同一进程内单调递增，测试不依赖真实时钟。
    pub(super) mq_clock: Mutex<u64>,
}

impl MockSessionResources {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            regions: Arc::new(Mutex::new(HashMap::new())),
            closing: Mutex::new(HashSet::new()),
            order: Mutex::new(Vec::new()),
            injection: Mutex::new(Injection::default()),
            writable: true,
            statuses: Arc::new(Mutex::new(Vec::new())),
            status_changed: Arc::new(tokio::sync::Notify::new()),
            load_gate: Mutex::new(None),
            append_gate: Mutex::new(None),
            inherited_load_gate: Mutex::new(None),
            flags_load_gate: Mutex::new(None),
            active_write_gate: Mutex::new(None),
            working_write_gate: Mutex::new(None),
            child_save_barrier: Mutex::new(None),
            fail_working_write: AtomicBool::new(false),
            reminder_append_gate: Mutex::new(None),
            archive_probe_gate: Mutex::new(None),
            claimed: Arc::new(AtomicBool::new(false)),
            claim_ledger: Arc::default(),
            fail_snapshot_at: AtomicUsize::new(0),
            snapshot_reads: AtomicUsize::new(0),
            history_read_only: AtomicBool::new(false),
            compaction_applied_hook: Mutex::new(None),
            mq: peri_acp_types::session::InMemoryMqStore::new(),
            mq_enqueue_failure: AtomicBool::new(false),
            mq_enqueue_uncertainty: Mutex::new(None),
            mq_enqueue_gate: Mutex::new(None),
            mq_history_failure: AtomicBool::new(false),
            mq_query_failures: AtomicUsize::new(0),
            mq_cancel_gate: Mutex::new(None),
            mq_cancel_failures: AtomicUsize::new(0),
            mq_cancel_ids: Mutex::new(Vec::new()),
            finalize_failures: AtomicUsize::new(0),
            finalize_attempts: AtomicUsize::new(0),
            finalize_message_ids: Mutex::new(Vec::new()),
            status_writes: AtomicUsize::new(0),
            finalize_requires_active: AtomicBool::new(false),
            terminal_status_failures: AtomicUsize::new(0),
            mq_clock: Mutex::new(0),
        })
    }

    /// 注册一次 compaction 已写入后的回调；回调在成功返回前执行一次。
    pub(crate) fn on_compaction_applied(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.compaction_applied_hook.lock().expect(
            "self compaction applied hook mutex must remain unpoisoned throughout the test",
        ) = Some(Box::new(hook));
    }

    /// 故障注入：让后续 MQ 入队全部失败。
    pub(crate) fn fail_mq_enqueues(&self) {
        self.mq_enqueue_failure.store(true, Ordering::SeqCst);
    }

    /// 故障注入：先放行 `skip` 次入队，再写入并返回 `PersistenceUncertain`（一次性）。
    pub(crate) fn fail_mq_enqueue_uncertain_after_write(&self, skip: usize) {
        *self.mq_enqueue_uncertainty.lock().expect(
            "self mq enqueue uncertainty mutex must remain unpoisoned throughout the test",
        ) = Some(MqEnqueueFault {
            skip,
            uncertainty: MqEnqueueUncertainty::AfterWrite,
        });
    }

    /// 故障注入：先放行 `skip` 次入队，再在不写入的情况下返回 `PersistenceUncertain`（一次性）。
    pub(crate) fn fail_mq_enqueue_uncertain_without_write(&self, skip: usize) {
        *self.mq_enqueue_uncertainty.lock().expect(
            "self mq enqueue uncertainty mutex must remain unpoisoned throughout the test",
        ) = Some(MqEnqueueFault {
            skip,
            uncertainty: MqEnqueueUncertainty::WithoutWrite,
        });
    }

    /// 故障注入：让后续 MQ 历史查询全部失败。
    pub(crate) fn fail_mq_history_lookup(&self) {
        self.mq_history_failure.store(true, Ordering::SeqCst);
    }

    /// 故障注入：让接下来的 `count` 次 MQ 查询失败。
    pub(crate) fn fail_next_mq_queries(&self, count: usize) {
        self.mq_query_failures.store(count, Ordering::SeqCst);
    }

    /// 取走已发生的 `mq_cancel` 入参（每次调用一条，含提交未知后的重试）。
    pub(crate) fn take_mq_cancel_ids(&self) -> Vec<MessageId> {
        std::mem::take(
            &mut *self
                .mq_cancel_ids
                .lock()
                .expect("self mq cancel ids mutex must remain unpoisoned throughout the test"),
        )
    }

    /// 故障注入：让接下来的 `count` 次无结果终态写入在写完工作意图、写状态前失败。
    ///
    /// 用来验证「部分写入不产生 Done + working」以及同一轮重试能否收敛。
    pub(crate) fn fail_next_terminal_status_writes(&self, count: usize) {
        self.terminal_status_failures.store(count, Ordering::SeqCst);
    }

    pub(crate) fn fail_next_finalizations(&self, count: usize) {
        self.finalize_failures.store(count, Ordering::SeqCst);
    }

    pub(crate) fn finalized_message_ids(&self) -> Vec<MessageId> {
        self.finalize_message_ids
            .lock()
            .expect("finalize IDs")
            .clone()
    }

    pub(crate) fn status_writes(&self) -> usize {
        self.status_writes.load(Ordering::SeqCst)
    }

    /// 当前 meta 状态序列（`(thread_id, status)`），只含真实发生变更的写入。
    pub(crate) fn statuses(&self) -> Vec<(ThreadId, String)> {
        self.statuses
            .lock()
            .expect("self statuses mutex must remain unpoisoned throughout the test")
            .iter()
            .map(|(id, status)| (id.clone(), status_name(*status).to_owned()))
            .collect()
    }

    /// 已登记 thread 快照（父子链断言用），按登记顺序。
    pub(crate) fn threads(&self) -> Vec<ThreadMeta> {
        let regions = self
            .regions
            .lock()
            .expect("self regions mutex must remain unpoisoned throughout the test");
        self.order
            .lock()
            .expect("self order mutex must remain unpoisoned throughout the test")
            .iter()
            .filter_map(|id| regions.get(id).and_then(|region| region.meta.clone()))
            .collect()
    }

    /// 清空全部会话的继承区（用例修复损坏夹具用）。
    pub(crate) fn clear_inherited(&self) {
        let mut regions = self
            .regions
            .lock()
            .expect("self regions mutex must remain unpoisoned throughout the test");
        let region_items = regions.values_mut();
        for region in region_items {
            region.inherited = InheritedContext::default();
        }
    }

    /// 写继承区（镜像迁移前 `store_inherited_context` 的测试用法）。
    pub(crate) async fn store_inherited_context(
        &self,
        id: &ThreadId,
        context: &InheritedContext,
    ) -> Result<(), anyhow::Error> {
        self.with_region(id, |region| region.inherited = context.clone());
        Ok(())
    }

    /// 关闭结算由上层写入整理后的提醒，MQ 只需删除水位仍一致的原行。
    pub(super) fn retained_selection(
        rows: &[peri_acp_types::session::MqEntry],
    ) -> peri_acp_types::session::MqReceiveSelection {
        use peri_acp_types::session::{
            ExecutionBinding, MqReceiveDisposition, MqReceiveItem, MqReceivePurpose,
            MqReceiveSelection,
        };

        MqReceiveSelection {
            items: rows
                .iter()
                .cloned()
                .map(|entry| MqReceiveItem {
                    entry,
                    disposition: MqReceiveDisposition::Suppress,
                })
                .collect(),
            purpose: MqReceivePurpose::NonModelSettlement,
            execution: ExecutionBinding {
                turn_id: Default::default(),
                attempt_id: Default::default(),
            },
        }
    }

    /// 写侧数据区入口（写入即登记：替身不区分「先建 thread 再写」与直接写）。
    pub(super) fn with_region<R>(&self, id: &ThreadId, work: impl FnOnce(&mut Region) -> R) -> R {
        let mut regions = self
            .regions
            .lock()
            .expect("self regions mutex must remain unpoisoned throughout the test");
        let region = regions.entry(id.clone()).or_default();
        let out = work(region);
        drop(regions);
        let mut order = self
            .order
            .lock()
            .expect("self order mutex must remain unpoisoned throughout the test");
        if !order.iter().any(|known| known == id) {
            order.push(id.clone());
        }
        out
    }

    /// 与数据面同构：child 必须逐字节沿用直接父会话已保存的 snapshot。
    pub(super) fn ensure_child_parent_snapshot(
        &self,
        parent: &ThreadId,
        frozen: &str,
    ) -> SessionResourceResult<()> {
        if self
            .region(parent)
            .and_then(|region| region.frozen)
            .as_deref()
            != Some(frozen)
        {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::InvalidInput {
                    detail: "child requires direct parent snapshot".into(),
                },
            ));
        }
        Ok(())
    }

    /// 读侧数据区快照；未登记 id 返回 `None`（trait 读取据此回答 `NotFound`）。
    pub(super) fn region(&self, id: &ThreadId) -> Option<RegionRead> {
        self.regions
            .lock()
            .expect("self regions mutex must remain unpoisoned throughout the test")
            .get(id)
            .map(|region| RegionRead {
                meta: region.meta.clone(),
                payloads: region.payloads.clone(),
                flags: region.flags.clone(),
                inherited: region.inherited.clone(),
                frozen: region.frozen.clone(),
                binding: region.binding.clone(),
            })
    }

    /// 夹具：登记一条**已绑定**会话（有 workspace 绑定与 frozen 快照）。
    ///
    /// 生产前置条件是「父会话有绑定与已持久化 frozen」，而 `create_thread` 登记的是无绑定
    /// 会话（legacy 语义）；需要 bound 语义的用例显式调用本方法，不靠替身默认值。
    pub(crate) fn register_bound_session(&self, id: &str, cwd: &str) {
        self.register_session_with_binding(id, cwd, fixture_binding(cwd));
    }

    pub(crate) fn register_session_with_binding(
        &self,
        id: &str,
        cwd: &str,
        binding: SessionBinding,
    ) {
        let mut meta = ThreadMeta::new_at(cwd, peri_time::now_wall());
        meta.id = id.to_owned();
        self.with_region(&id.to_owned(), |region| {
            region.binding = Some(binding);
            region.frozen = Some(fixture_frozen());
            region.meta = Some(meta);
        });
    }

    /// 状态写入入口：只在值真的变化时记录并唤醒等待者。
    pub(super) fn write_status(&self, id: &ThreadId, status: AgentStatus) {
        self.status_writes.fetch_add(1, Ordering::SeqCst);
        write_status_shared(
            &self.regions,
            &self.statuses,
            &self.status_changed,
            id,
            status,
        );
    }

    /// durable 工作意图写入：只改 meta 的那一列，不进入状态序列。
    pub(super) fn write_work_state(&self, id: &ThreadId, state: WorkState) {
        write_work_state_shared(&self.regions, id, state);
    }

    /// 上下文占用快照写入：只改 meta 的那一列。
    pub(super) fn write_context_usage(&self, id: &ThreadId, tokens: Option<u64>) {
        self.with_region(id, |region| {
            let mut meta = region
                .meta
                .clone()
                .unwrap_or_else(|| ThreadMeta::new_at("/test", peri_time::now_wall()));
            meta.id = id.clone();
            meta.context_usage_tokens = tokens;
            region.meta = Some(meta);
        });
    }

    /// 切换为只读能力面（测试后端能力差异用）。
    pub(crate) fn restrict_to_history_read_only(&self) {
        self.history_read_only.store(true, Ordering::SeqCst);
    }

    /// mutation 的能力面准入：只读能力面下必须在副作用前失败。
    pub(super) fn ensure_writable(&self) -> SessionResourceResult<()> {
        if self.history_read_only.load(Ordering::SeqCst) {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Unsupported,
            ));
        }
        Ok(())
    }

    /// 取走并等待一个阶段门（未设置时立即返回）。
    pub(super) async fn wait_gate(gate: &Mutex<Option<ResumeLoadGate>>) {
        let gate = gate
            .lock()
            .expect("gate lock mutex must remain unpoisoned throughout the test")
            .take();
        if let Some(gate) = gate {
            gate.wait().await;
        }
    }
}

/// 只读的数据区快照（读路径不需要持有锁，替身数据量小）。
pub(super) struct RegionRead {
    pub(super) meta: Option<ThreadMeta>,
    pub(super) payloads: Vec<PersistedPayload>,
    pub(super) flags: HashMap<MessageId, MessageFlags>,
    pub(super) inherited: InheritedContext,
    pub(super) frozen: Option<String>,
    pub(super) binding: Option<SessionBinding>,
}

/// 共享的状态写入：只在值变化时记录 + 唤醒（认领 handle 与门面用同一份事实）。
pub(super) fn write_status_shared(
    regions: &Mutex<HashMap<ThreadId, Region>>,
    statuses: &Mutex<Vec<(ThreadId, AgentStatus)>>,
    status_changed: &tokio::sync::Notify,
    id: &ThreadId,
    status: AgentStatus,
) {
    {
        let mut regions = regions
            .lock()
            .expect("regions lock mutex must remain unpoisoned throughout the test");
        let region = regions.entry(id.clone()).or_default();
        if region
            .meta
            .as_ref()
            .is_some_and(|meta| meta.agent_status == status)
        {
            return;
        }
        let mut meta = region
            .meta
            .clone()
            .unwrap_or_else(|| ThreadMeta::new_at("/test", peri_time::now_wall()));
        meta.id = id.clone();
        meta.agent_status = status;
        region.meta = Some(meta);
    }
    statuses
        .lock()
        .expect("statuses lock mutex must remain unpoisoned throughout the test")
        .push((id.clone(), status));
    status_changed.notify_waiters();
}

pub(super) fn write_work_state_shared(
    regions: &Mutex<HashMap<ThreadId, Region>>,
    id: &ThreadId,
    state: WorkState,
) {
    let mut regions = regions
        .lock()
        .expect("regions lock mutex must remain unpoisoned throughout the test");
    let region = regions.entry(id.clone()).or_default();
    let mut meta = region
        .meta
        .clone()
        .unwrap_or_else(|| ThreadMeta::new_at("/test", peri_time::now_wall()));
    meta.id = id.clone();
    meta.work_state = state;
    region.meta = Some(meta);
}

pub(super) fn status_name(status: AgentStatus) -> &'static str {
    status.as_str()
}

/// `claim_child_resume` 返回的认领：语义与资源实现一致——结清时恢复到认领前的
/// 状态与工作意图，且记录已被新任务改写时放弃补偿。
pub(super) struct MockResumeClaim {
    pub(super) claimed: Arc<AtomicBool>,
    pub(super) regions: Arc<Mutex<HashMap<ThreadId, Region>>>,
    pub(super) statuses: Arc<Mutex<Vec<(ThreadId, AgentStatus)>>>,
    pub(super) status_changed: Arc<tokio::sync::Notify>,
    pub(super) claim_ledger: Arc<Mutex<ClaimLedger>>,
    pub(super) claim_nonce: u64,
    pub(super) child: ThreadId,
    pub(super) previous: AgentStatus,
    pub(super) previous_work_state: WorkState,
    pub(super) settled: AtomicBool,
}

#[async_trait]
impl ChildResumeClaim for MockResumeClaim {
    async fn mark_running(&self) -> SessionResourceResult<()> {
        write_status_shared(
            &self.regions,
            &self.statuses,
            &self.status_changed,
            &self.child,
            AgentStatus::Active,
        );
        Ok(())
    }

    async fn hand_off_to_background(&self) -> SessionResourceResult<()> {
        self.mark_running().await
    }

    async fn mark_failed(&self) -> SessionResourceResult<()> {
        self.settle(None);
        Ok(())
    }

    async fn mark_terminated(&self) -> SessionResourceResult<()> {
        self.settle(None);
        Ok(())
    }

    async fn finish_with_status(&self, status: AgentStatus) -> SessionResourceResult<bool> {
        Ok(self.settle(Some(status)))
    }
}

impl MockResumeClaim {
    /// 恢复到认领前的状态；请求终态时在同一把锁内提交，返回是否仍归本次认领所有。
    ///
    /// 与资源实现同构：先校验世代仍属于本次认领，再检查状态列未被第三方改写，
    /// 两列在同一把锁内恢复；重复结清是 no-op。
    pub(super) fn settle(&self, terminal: Option<AgentStatus>) -> bool {
        if self.settled.swap(true, Ordering::SeqCst) {
            return false;
        }
        let owns_generation = self
            .claim_ledger
            .lock()
            .expect("self claim ledger mutex must remain unpoisoned throughout the test")
            .current
            .get(&self.child)
            .copied()
            == Some(self.claim_nonce);
        if !owns_generation {
            tracing::warn!(
                thread_id = %self.child,
                claim_nonce = self.claim_nonce,
                "mock resume claim rollback skipped: a newer claim owns this child"
            );
            return false;
        }
        let mut restored = None;
        {
            let mut regions = self
                .regions
                .lock()
                .expect("self regions mutex must remain unpoisoned throughout the test");
            let Some(region) = regions.get_mut(&self.child) else {
                return false;
            };
            let Some(meta) = region.meta.as_mut() else {
                return false;
            };
            if meta.agent_status != AgentStatus::Active {
                tracing::warn!(
                    thread_id = %self.child,
                    status = ?meta.agent_status,
                    work_state = ?meta.work_state,
                    previous_status = ?self.previous,
                    previous_work_state = ?self.previous_work_state,
                    "mock resume claim rollback skipped: record no longer belongs to this claim"
                );
                return false;
            }
            // 工作意图可能已被本次运行写成终态：只跳过这一列的回滚，终态仍由本次
            // 认领提交。
            if meta.work_state == WorkState::Working || meta.work_state == self.previous_work_state
            {
                meta.work_state = self.previous_work_state;
                meta.agent_status = self.previous;
                restored = Some(self.previous);
            }
            if let Some(status) = terminal {
                meta.agent_status = status;
            }
        }
        {
            let mut statuses = self
                .statuses
                .lock()
                .expect("self statuses mutex must remain unpoisoned throughout the test");
            // 与门面写入同构：只记录真实状态转换。终态与恢复值相同时，两次写入
            // 只产生一个序列项。
            if let Some(previous) = restored {
                statuses.push((self.child.clone(), previous));
            }
            if let Some(status) = terminal {
                if restored != Some(status) {
                    statuses.push((self.child.clone(), status));
                }
            }
        }
        self.status_changed.notify_waiters();
        self.claimed.store(false, Ordering::SeqCst);
        true
    }
}
