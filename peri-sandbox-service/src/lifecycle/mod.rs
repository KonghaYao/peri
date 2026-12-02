//! 每逻辑环境的生命周期：reserve → ensure（single-flight）→ ready → close → stopped。
//!
//! 与 Bun `swarm/manager.ts` 对齐的部分：预留只写绑定、不建目录；并发 `ensure`
//! 只启动一次；idle 回收保留绑定与工作区；启动失败清理 instance 并记录 `failed`。
//! 对齐后仍**刻意不同**的一点（S2 验收要求）：idle 回收后不再保留内存 reservation，
//! 投影为 `stopped` 并保留 `lastRunId`；重新 `POST lazy` 才会变成
//! `reserved/lastRunId=null` 从而可唤醒。
//!
//! 删除屏障：close 在触碰 instance、目录或绑定之前先等待所有
//! [`Manager::acquire_workspace_write`] lease 结算。文件桥（S4/S5）只使用这个接口，
//! manager 不感知写协议。start commit 另有一道次序：提交任务全程持有该环境的
//! 提交锁，close 在读取 running/绑定并 `forget` 之前取同一把锁，因此
//! `DELETE ?deleteData=true` 的 `forget` 必然排在所有在途提交之后，不会被写回。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use crate::bindings::{Binding, BindingsStore};
use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::worker::{Worker, WorkerLauncher, WorkerSpec};

mod description;
mod fs_guard;
pub mod launch;
pub mod provider;
mod start_commit;
pub mod worker;

use description::{binding_description, format_timestamp, Reservation};
pub use description::{
    CloseOutcome, SandboxDescription, SandboxFailure, SandboxState, SwarmIdleSweepResult,
};
pub use launch::{SrtRuntime, SystemdLimits};
pub use provider::{select_provider, ProviderKind};

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// manager 构造输入。
pub struct ManagerConfig {
    /// 已准备（真实目录、0700）的沙箱根目录。
    pub root: PathBuf,
    /// 已加载的绑定存储。
    pub bindings: Arc<BindingsStore>,
    /// idle 阈值；`0` 关闭回收。
    pub idle_ms: u64,
    /// worker 启动器。
    pub launcher: Arc<dyn WorkerLauncher>,
}

/// 进程内生命周期注册表。
#[derive(Clone)]
pub struct Manager {
    inner: Arc<Inner>,
}

struct Inner {
    root: PathBuf,
    bindings: Arc<BindingsStore>,
    idle_ms: u64,
    launcher: Arc<dyn WorkerLauncher>,
    now: Clock,
    state: std::sync::Mutex<State>,
    start_gates: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// 每个环境的身份提交锁：start commit 任务全程持有，close 与 `reserve` 在读取
    /// `running`/绑定或写盘前取同一把锁（见 [`Manager::commit_lock`]）。
    commit_locks: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    close_serials: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    registry: std::sync::Mutex<Registry>,
    close_epoch: tokio::sync::watch::Sender<u64>,
    in_flight: std::sync::Mutex<HashMap<String, usize>>,
}

#[derive(Default)]
struct State {
    running: HashMap<String, Running>,
    reservations: HashMap<String, Reservation>,
    /// `stop_incomplete` 后禁止自动重启，直到重新预留。
    blocked: HashSet<String>,
}

struct Running {
    worker: Arc<dyn Worker>,
    run_id: String,
    sandbox_id: String,
    workspace_path: String,
    last_used_at: DateTime<Utc>,
    tasks_busy: Arc<AtomicBool>,
}

/// close 与 workspace 写 lease 共享的同步区。
#[derive(Default)]
struct Registry {
    closing: HashSet<String>,
    writes: BTreeMap<String, WriteSlot>,
}

#[derive(Default)]
struct WriteSlot {
    count: usize,
    waiters: Vec<oneshot::Sender<()>>,
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Manager {
    /// 构造 manager；根目录与绑定已由调用方准备好。
    pub fn new(config: ManagerConfig) -> Result<Self, SwarmError> {
        Self::new_with_clock(config, Utc::now)
    }

    /// 注入时钟（测试用）。
    pub fn new_with_clock(
        config: ManagerConfig,
        now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Result<Self, SwarmError> {
        Ok(Self {
            inner: Arc::new(Inner {
                root: config.root,
                bindings: config.bindings,
                idle_ms: config.idle_ms,
                launcher: config.launcher,
                now: Arc::new(now),
                state: std::sync::Mutex::new(State::default()),
                start_gates: std::sync::Mutex::new(HashMap::new()),
                commit_locks: std::sync::Mutex::new(HashMap::new()),
                close_serials: std::sync::Mutex::new(HashMap::new()),
                registry: std::sync::Mutex::new(Registry::default()),
                close_epoch: tokio::sync::watch::channel(0).0,
                in_flight: std::sync::Mutex::new(HashMap::new()),
            }),
        })
    }

    /// 沙箱根目录。
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    /// idle 阈值（毫秒）。
    #[must_use]
    pub fn idle_ms(&self) -> u64 {
        self.inner.idle_ms
    }

    /// 单个环境的对外投影；`None` 表示无运行、预留或绑定。
    pub async fn describe(&self, logical_env_id: &str) -> Option<SandboxDescription> {
        {
            let state = lock(&self.inner.state);
            if let Some(running) = state.running.get(logical_env_id) {
                return Some(running.description(logical_env_id));
            }
            if let Some(reservation) = state.reservations.get(logical_env_id) {
                return Some(reservation.description(logical_env_id));
            }
        }
        let binding = self.inner.bindings.get(logical_env_id).await?;
        Some(binding_description(logical_env_id, &binding))
    }

    /// 是否运行中。
    pub async fn is_running(&self, logical_env_id: &str) -> bool {
        lock(&self.inner.state).running.contains_key(logical_env_id)
    }

    /// 运行中实例的进程内 MCP 服务；未运行时 `None`。
    #[must_use]
    pub fn mcp_backend(
        &self,
        logical_env_id: &str,
    ) -> Option<Arc<crate::mcp::backend::SandboxMcp>> {
        lock(&self.inner.state)
            .running
            .get(logical_env_id)
            .and_then(|running| running.worker.mcp())
    }

    /// 运行中 provider 的 `serverInfo.version`（管理面投影使用）。
    #[must_use]
    pub fn provider_version(&self, logical_env_id: &str) -> Option<String> {
        lock(&self.inner.state)
            .running
            .get(logical_env_id)
            .and_then(|running| running.worker.provider_version())
    }

    /// 预留：只写绑定，不建目录、不起 worker。
    ///
    /// 成功返回以 `bindings.json` 持久写入成功为前提；写失败不留下内存预留，
    /// 重试会真正再次写盘。
    pub async fn reserve(&self, logical_env_id: &str) -> Result<SandboxDescription, SwarmError> {
        self.when_close_settled(logical_env_id).await;
        let gate = self.start_gate(logical_env_id);
        let _guard = gate.lock().await;
        // 与在途 start commit 互斥：下面「按描述补写绑定」的判定和写入之间不能
        // 插进一次尚未结算的提交，否则会留下「内存 Failed + 磁盘带 runId」。
        let _commit = self.commit_lock(logical_env_id).lock_owned().await;
        if let Some(description) = self.describe(logical_env_id).await {
            if matches!(
                description.state,
                SandboxState::Reserved | SandboxState::Starting | SandboxState::Ready
            ) {
                // 成功回执必须对应已确认的持久身份：内存里的 reserved/starting/ready
                // 可能是此前提交未完成的残留（例如进程在提交任务完成前退出），
                // 缺失时按描述补写，不新增状态机。
                if self.inner.bindings.get(logical_env_id).await.is_none() {
                    let now = (self.inner.now)();
                    self.persist_binding(
                        logical_env_id,
                        &description.sandbox_id,
                        &description.workspace_path,
                        description.run_id.as_deref(),
                        now,
                    )
                    .await?;
                }
                return Ok(description);
            }
        }
        let binding = self.inner.bindings.get(logical_env_id).await;
        let now = (self.inner.now)();
        // 只构造候选预留，不提交到 state；落盘成功后再整体写入。
        let reservation = {
            let state = lock(&self.inner.state);
            let mut reservation = match state.reservations.get(logical_env_id) {
                Some(reservation) => reservation.clone(),
                None => Reservation::new(logical_env_id, binding.as_ref(), &self.inner.root, now)?,
            };
            reservation.state = SandboxState::Reserved;
            // 重新预留必须回到「从未启动」，否则 stopped 绑定无法唤醒。
            reservation.last_run_id = None;
            reservation.last_error = None;
            reservation.last_used_at = now;
            reservation
        };
        self.persist_binding(
            logical_env_id,
            &reservation.sandbox_id,
            &reservation.workspace_path,
            None,
            now,
        )
        .await?;
        {
            let mut state = lock(&self.inner.state);
            state.blocked.remove(logical_env_id);
            state
                .reservations
                .insert(logical_env_id.to_owned(), reservation.clone());
        }
        Ok(reservation.description(logical_env_id))
    }

    /// 启动（或复用）实例；并发调用只启动一次。
    pub async fn ensure(&self, logical_env_id: &str) -> Result<SandboxDescription, SwarmError> {
        self.when_close_settled(logical_env_id).await;
        let gate = self.start_gate(logical_env_id);
        let _guard = gate.lock().await;
        if let Some((sandbox_id, workspace_path, run_id)) = self.running_snapshot(logical_env_id) {
            let now = (self.inner.now)();
            self.persist_binding(
                logical_env_id,
                &sandbox_id,
                &workspace_path,
                Some(&run_id),
                now,
            )
            .await?;
            return self.describe(logical_env_id).await.ok_or_else(|| {
                SwarmError::new(
                    ErrorCode::InternalError,
                    "running sandbox lost its description.",
                )
            });
        }
        if lock(&self.inner.state).blocked.contains(logical_env_id) {
            return Err(SwarmError::new(
                ErrorCode::StopIncomplete,
                "sandbox stop was not confirmed; refusing to restart it until it is reserved again.",
            ));
        }
        let reservation = self.begin_reservation(logical_env_id).await?;
        let started_at = (self.inner.now)();
        let workspace = PathBuf::from(&reservation.workspace_path);
        let sandbox_root = self.inner.root.join(&reservation.sandbox_id);
        if let Err(error) = fs_guard::prepare_workspace(&self.inner.root, &sandbox_root, &workspace)
        {
            let message = error.message().to_owned();
            let code = error.code();
            self.mark_failed(
                logical_env_id,
                &reservation,
                code,
                message.clone(),
                started_at,
            );
            return Err(SwarmError::new(code, message));
        }
        let run_id = new_run_id();
        let spec = WorkerSpec {
            sandbox_id: reservation.sandbox_id.clone(),
            run_id: run_id.clone(),
            workspace_path: workspace,
        };
        let worker = match self.inner.launcher.start(spec).await {
            Ok(worker) => worker,
            Err(error) => {
                let code = error.code().as_error_code();
                self.mark_failed(
                    logical_env_id,
                    &reservation,
                    code,
                    error.message().to_owned(),
                    (self.inner.now)(),
                );
                return Err(SwarmError::new(code, error.message().to_owned()));
            }
        };
        let started_at = (self.inner.now)();
        // 登记 Ready、持久化绑定与失败回滚放在同一个 owned 任务里：调用方在
        // `await` 处被取消时任务仍会完成或回滚。
        start_commit::commit_start(
            self,
            logical_env_id,
            &reservation,
            &run_id,
            worker,
            started_at,
        )
        .await
    }

    /// 只有「预留中」或「绑定 `lastRunId=null`」才能自动启动；stopped 不复活。
    pub async fn can_start(&self, logical_env_id: &str) -> bool {
        {
            let state = lock(&self.inner.state);
            if state.blocked.contains(logical_env_id) {
                return false;
            }
            if state.reservations.contains_key(logical_env_id) {
                return true;
            }
        }
        matches!(
            self.inner.bindings.get(logical_env_id).await,
            Some(binding) if binding.last_run_id.is_none()
        )
    }

    /// MCP 路由入口：停止态且无预留时返回 `None`（路由映射 404）。
    pub async fn ensure_for_request(
        &self,
        logical_env_id: &str,
    ) -> Result<Option<SandboxDescription>, SwarmError> {
        self.when_close_settled(logical_env_id).await;
        if !self.is_running(logical_env_id).await && !self.can_start(logical_env_id).await {
            return Ok(None);
        }
        self.ensure(logical_env_id).await.map(Some)
    }

    /// 关闭一个环境；`delete_data` 时同时删除目录与绑定。
    pub async fn close(
        &self,
        logical_env_id: &str,
        delete_data: bool,
    ) -> Result<CloseOutcome, SwarmError> {
        self.close_internal(logical_env_id, delete_data, false)
            .await
    }

    async fn close_internal(
        &self,
        logical_env_id: &str,
        delete_data: bool,
        require_idle: bool,
    ) -> Result<CloseOutcome, SwarmError> {
        let serial = self.close_serial(logical_env_id);
        let _serial = serial.lock().await;
        // start gate 持到 close 结束：close 开始后不再有新的 start commit 进入。
        let gate = self.start_gate(logical_env_id);
        let _gate = gate.lock().await;
        self.begin_close(logical_env_id);
        let registration = CloseRegistration {
            manager: self,
            logical_env_id,
        };
        let outcome = if require_idle && !self.idle_reclaimable(logical_env_id).await {
            Ok(CloseOutcome {
                found: true,
                closed: false,
                deleted_data: false,
            })
        } else {
            self.close_locked(logical_env_id, delete_data).await
        };
        // 先清 closing 再放闸门：等到闸门的 `ensure`/`reserve` 不会落在
        // 「闸门已释放、closing 仍在」的窗口里，也不会与本次 close 的尾段交错。
        drop(registration);
        outcome
    }

    async fn close_locked(
        &self,
        logical_env_id: &str,
        delete_data: bool,
    ) -> Result<CloseOutcome, SwarmError> {
        // 在途 start commit 必须先结算：提交任务从 spawn 之前就持有该环境的提交
        // 锁，拿到锁即代表此前的提交已写盘或已回滚。start gate 已在
        // `close_internal` 持有，因此这里不会与新的提交竞争。
        let _commit = self.commit_lock(logical_env_id).lock_owned().await;
        // 删除屏障：写 lease 未结算前不触碰 instance、目录或绑定。
        self.writes_settled(logical_env_id).await;

        // 运行中的 entry 在停止成功前保留：`describe` 不会在进程仍存活时谎报
        // stopped，新的 ensure 也会先在 `when_close_settled` 等待本次 close。
        let running = {
            let state = lock(&self.inner.state);
            state.running.get(logical_env_id).map(|running| {
                (
                    Arc::clone(&running.worker),
                    running.sandbox_id.clone(),
                    running.workspace_path.clone(),
                    running.run_id.clone(),
                )
            })
        };
        let reservation = lock(&self.inner.state).reservations.remove(logical_env_id);
        let binding = self.inner.bindings.get(logical_env_id).await;
        let found = running.is_some() || reservation.is_some() || binding.is_some();
        if !found {
            return Ok(CloseOutcome {
                found: false,
                closed: false,
                deleted_data: false,
            });
        }
        let sandbox_id = running
            .as_ref()
            .map(|(_, sandbox_id, _, _)| sandbox_id.clone())
            .or_else(|| {
                reservation
                    .as_ref()
                    .map(|reservation| reservation.sandbox_id.clone())
            })
            .or_else(|| binding.as_ref().map(|binding| binding.sandbox_id.clone()));

        let mut closed = false;
        if let Some((worker, sandbox_id, workspace_path, run_id)) = running {
            match worker.stop().await {
                Ok(()) => {
                    closed = true;
                    lock(&self.inner.state).running.remove(logical_env_id);
                }
                Err(error) => {
                    let now = (self.inner.now)();
                    let failed = Reservation {
                        sandbox_id,
                        workspace_path,
                        last_run_id: Some(run_id),
                        state: SandboxState::Failed,
                        last_used_at: now,
                        last_error: Some(SandboxFailure {
                            code: ErrorCode::StopIncomplete.as_str().to_owned(),
                            message: error.message().to_owned(),
                        }),
                    };
                    {
                        let mut state = lock(&self.inner.state);
                        state.running.remove(logical_env_id);
                        state.reservations.insert(logical_env_id.to_owned(), failed);
                        state.blocked.insert(logical_env_id.to_owned());
                    }
                    return Err(SwarmError::new(
                        ErrorCode::StopIncomplete,
                        error.message().to_owned(),
                    ));
                }
            }
        }
        if delete_data {
            if let Some(sandbox_id) = sandbox_id.as_deref() {
                remove_sandbox_dir(&self.inner.root, sandbox_id).await?;
            }
        }
        lock(&self.inner.state).blocked.remove(logical_env_id);
        if delete_data {
            self.inner.bindings.forget(logical_env_id).await?;
        } else if let Some(binding) = binding {
            let now = (self.inner.now)();
            self.persist_binding(
                logical_env_id,
                &binding.sandbox_id,
                &binding.workspace_path,
                binding.last_run_id.as_deref(),
                now,
            )
            .await?;
        }
        Ok(CloseOutcome {
            found: true,
            closed,
            deleted_data: delete_data,
        })
    }

    /// idle 扫描：只回收 `ready`、无在途请求、无任务且越过阈值的环境。
    ///
    /// 回收不删除数据；绑定保留 `lastRunId`，因此 `describe` 变为 `stopped`。
    pub async fn sweep_idle(&self) -> SwarmIdleSweepResult {
        let mut result = SwarmIdleSweepResult::default();
        if self.inner.idle_ms == 0 {
            return result;
        }
        let now = (self.inner.now)();
        let threshold = i64::try_from(self.inner.idle_ms).unwrap_or(i64::MAX);
        let candidates: Vec<(String, String)> = {
            let state = lock(&self.inner.state);
            state
                .running
                .iter()
                .filter(|(_, running)| {
                    now.signed_duration_since(running.last_used_at)
                        .num_milliseconds()
                        >= threshold
                })
                .map(|(id, running)| (id.clone(), format_timestamp(running.last_used_at)))
                .collect()
        };
        for (logical_env_id, last_used_at) in candidates {
            if self.is_closing(&logical_env_id) {
                continue;
            }
            if self.in_flight_count(&logical_env_id) > 0 || self.tasks_busy(&logical_env_id) {
                result.in_flight.push(logical_env_id);
                continue;
            }
            match self.close_internal(&logical_env_id, false, true).await {
                Ok(outcome) if outcome.closed => {
                    tracing::info!(
                        event = "swarm_sandbox_reclaimed",
                        logical_env_id = %logical_env_id,
                        closed = outcome.closed,
                        idle_ms = self.inner.idle_ms,
                        last_used_at = %last_used_at,
                        "sandbox reclaimed"
                    );
                    result.reclaimed.push(logical_env_id);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::error!(
                        logical_env_id = %logical_env_id,
                        error = %error,
                        "sandbox idle reclaim failed"
                    );
                }
            }
        }
        result
    }

    /// 关闭所有运行中的实例（不删数据）；返回失败列表。
    pub async fn close_all(&self) -> Vec<SwarmError> {
        let gate_ids: Vec<String> = lock(&self.inner.start_gates).keys().cloned().collect();
        for logical_env_id in gate_ids {
            let gate = self.start_gate(&logical_env_id);
            let _guard = gate.lock().await;
        }
        let ids: Vec<String> = lock(&self.inner.state).running.keys().cloned().collect();
        let mut failures = Vec::new();
        for logical_env_id in ids {
            if let Err(error) = self.close(&logical_env_id, false).await {
                failures.push(error);
            }
        }
        lock(&self.inner.state).reservations.clear();
        failures
    }

    /// 标记一次在途代理请求；guard drop 时结算并从该时刻重新计时。
    pub fn begin_request(&self, logical_env_id: &str) -> RequestGuard {
        {
            let mut in_flight = lock(&self.inner.in_flight);
            *in_flight.entry(logical_env_id.to_owned()).or_insert(0) += 1;
        }
        self.touch(logical_env_id);
        RequestGuard {
            manager: self.clone(),
            logical_env_id: logical_env_id.to_owned(),
            released: AtomicBool::new(false),
        }
    }

    /// 当前在途请求数。
    #[must_use]
    pub fn in_flight_count(&self, logical_env_id: &str) -> usize {
        lock(&self.inner.in_flight)
            .get(logical_env_id)
            .copied()
            .unwrap_or(0)
    }

    /// 标记 provider 任务活动（S3 接入 `watchTaskActivity` 后使用）。
    pub fn set_tasks_busy(&self, logical_env_id: &str, busy: bool) {
        if let Some(running) = lock(&self.inner.state).running.get(logical_env_id) {
            running.tasks_busy.store(busy, Ordering::Release);
        }
    }

    /// 取一个工作区写 lease；close 会等待所有 lease 结算后才删除目录/绑定。
    ///
    /// 与 close 的 closing 标记在同一把同步锁下判定，避免「close 检查完计数后
    /// 新写进入」的窗口。lease 的释放是幂等的，drop 时唤醒 close 的等待者。
    pub async fn acquire_workspace_write(&self, logical_env_id: &str) -> WorkspaceLease {
        loop {
            {
                let mut registry = lock(&self.inner.registry);
                if !registry.closing.contains(logical_env_id) {
                    registry
                        .writes
                        .entry(logical_env_id.to_owned())
                        .or_default()
                        .count += 1;
                    return WorkspaceLease {
                        manager: self.clone(),
                        logical_env_id: logical_env_id.to_owned(),
                        released: AtomicBool::new(false),
                    };
                }
            }
            self.when_close_settled(logical_env_id).await;
        }
    }

    async fn begin_reservation(&self, logical_env_id: &str) -> Result<Reservation, SwarmError> {
        let binding = self.inner.bindings.get(logical_env_id).await;
        let now = (self.inner.now)();
        let mut state = lock(&self.inner.state);
        let mut reservation = match state.reservations.remove(logical_env_id) {
            Some(reservation) => reservation,
            None => Reservation::new(logical_env_id, binding.as_ref(), &self.inner.root, now)?,
        };
        reservation.state = SandboxState::Starting;
        reservation.last_error = None;
        reservation.last_used_at = now;
        state
            .reservations
            .insert(logical_env_id.to_owned(), reservation.clone());
        Ok(reservation)
    }

    fn mark_failed(
        &self,
        logical_env_id: &str,
        reservation: &Reservation,
        code: ErrorCode,
        message: String,
        now: DateTime<Utc>,
    ) {
        let failed = Reservation {
            sandbox_id: reservation.sandbox_id.clone(),
            workspace_path: reservation.workspace_path.clone(),
            last_run_id: reservation.last_run_id.clone(),
            state: SandboxState::Failed,
            last_used_at: now,
            last_error: Some(SandboxFailure {
                code: code.as_str().to_owned(),
                message,
            }),
        };
        lock(&self.inner.state)
            .reservations
            .insert(logical_env_id.to_owned(), failed);
    }

    fn running_snapshot(&self, logical_env_id: &str) -> Option<(String, String, String)> {
        lock(&self.inner.state)
            .running
            .get(logical_env_id)
            .map(|running| {
                (
                    running.sandbox_id.clone(),
                    running.workspace_path.clone(),
                    running.run_id.clone(),
                )
            })
    }

    async fn persist_binding(
        &self,
        logical_env_id: &str,
        sandbox_id: &str,
        workspace_path: &str,
        last_run_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), SwarmError> {
        self.inner
            .bindings
            .record(
                logical_env_id,
                Binding {
                    sandbox_id: sandbox_id.to_owned(),
                    workspace_path: workspace_path.to_owned(),
                    last_run_id: last_run_id.map(str::to_owned),
                    last_used_at: format_timestamp(now),
                },
            )
            .await
    }

    fn touch(&self, logical_env_id: &str) {
        let now = (self.inner.now)();
        if let Some(running) = lock(&self.inner.state).running.get_mut(logical_env_id) {
            running.last_used_at = now;
        }
    }

    fn tasks_busy(&self, logical_env_id: &str) -> bool {
        let (flag, mcp) = {
            let state = lock(&self.inner.state);
            match state.running.get(logical_env_id) {
                Some(running) => (
                    running.tasks_busy.load(Ordering::Acquire),
                    running.worker.mcp(),
                ),
                None => (false, None),
            }
        };
        flag || mcp.is_some_and(|mcp| mcp.tasks_busy())
    }

    async fn idle_reclaimable(&self, logical_env_id: &str) -> bool {
        let threshold = i64::try_from(self.inner.idle_ms).unwrap_or(i64::MAX);
        let now = (self.inner.now)();
        let idle = {
            let state = lock(&self.inner.state);
            match state.running.get(logical_env_id) {
                Some(running) => {
                    now.signed_duration_since(running.last_used_at)
                        .num_milliseconds()
                        >= threshold
                }
                None => false,
            }
        };
        idle && self.in_flight_count(logical_env_id) == 0 && !self.tasks_busy(logical_env_id)
    }

    fn start_gate(&self, logical_env_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            lock(&self.inner.start_gates)
                .entry(logical_env_id.to_owned())
                .or_default(),
        )
    }

    /// 该环境的身份提交锁。
    ///
    /// 一次提交包含「内存登记 Ready + 绑定落盘 + 失败回滚」，这三步必须在同一把
    /// 锁下与 close 的 `forget`、`reserve` 的补写互斥。与 `start_gate` 的区别：
    /// gate 保护「启动流程」，随调用方 future 取消而释放；提交锁由 owned 提交任务
    /// 持有到提交结算，因此取消过的启动仍会把它排进 close 之前。
    fn commit_lock(&self, logical_env_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            lock(&self.inner.commit_locks)
                .entry(logical_env_id.to_owned())
                .or_default(),
        )
    }

    fn close_serial(&self, logical_env_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            lock(&self.inner.close_serials)
                .entry(logical_env_id.to_owned())
                .or_default(),
        )
    }

    fn begin_close(&self, logical_env_id: &str) {
        lock(&self.inner.registry)
            .closing
            .insert(logical_env_id.to_owned());
    }

    fn end_close(&self, logical_env_id: &str) {
        lock(&self.inner.registry).closing.remove(logical_env_id);
        self.inner
            .close_epoch
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }

    fn is_closing(&self, logical_env_id: &str) -> bool {
        lock(&self.inner.registry).closing.contains(logical_env_id)
    }

    /// 等待该环境当前的 close 结算；新 close 开始时继续等待。
    pub async fn when_close_settled(&self, logical_env_id: &str) {
        loop {
            if !self.is_closing(logical_env_id) {
                return;
            }
            let mut receiver = self.inner.close_epoch.subscribe();
            if !self.is_closing(logical_env_id) {
                return;
            }
            if receiver.changed().await.is_err() {
                return;
            }
        }
    }

    async fn writes_settled(&self, logical_env_id: &str) {
        let receiver = {
            let mut registry = lock(&self.inner.registry);
            match registry.writes.get_mut(logical_env_id) {
                Some(slot) if slot.count > 0 => {
                    let (sender, receiver) = oneshot::channel();
                    slot.waiters.push(sender);
                    Some(receiver)
                }
                _ => None,
            }
        };
        if let Some(receiver) = receiver {
            let _ = receiver.await;
        }
    }

    fn release_write(&self, logical_env_id: &str) {
        let waiters = {
            let mut registry = lock(&self.inner.registry);
            let Some(slot) = registry.writes.get_mut(logical_env_id) else {
                return;
            };
            slot.count = slot.count.saturating_sub(1);
            if slot.count > 0 {
                return;
            }
            registry
                .writes
                .remove(logical_env_id)
                .map(|slot| slot.waiters)
                .unwrap_or_default()
        };
        for waiter in waiters {
            let _ = waiter.send(());
        }
    }
}

impl Running {
    fn description(&self, logical_env_id: &str) -> SandboxDescription {
        SandboxDescription {
            logical_env_id: logical_env_id.to_owned(),
            sandbox_id: self.sandbox_id.clone(),
            state: SandboxState::Ready,
            run_id: Some(self.run_id.clone()),
            workspace_path: self.workspace_path.clone(),
            last_used_at: format_timestamp(self.last_used_at),
            last_error: None,
        }
    }
}

async fn remove_sandbox_dir(root: &Path, sandbox_id: &str) -> Result<(), SwarmError> {
    let path = root.join(sandbox_id);
    match tokio::fs::remove_dir_all(&path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(SwarmError::new(
            ErrorCode::InternalError,
            format!(
                "cannot delete the sandbox directory {}: {error}",
                path.display()
            ),
        )),
    }
}

/// `run_` + 24 hex；与 Bun `run_${randomBytes(12).toString('hex')}` 同形。
fn new_run_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let digest = Sha256::digest(format!("{nanos}:{}:{counter}", std::process::id()).as_bytes());
    let mut run_id = String::with_capacity(28);
    run_id.push_str("run_");
    for byte in digest.iter().take(12) {
        run_id.push(hex_digit(byte >> 4));
        run_id.push(hex_digit(byte & 0x0f));
    }
    run_id
}

fn hex_digit(value: u8) -> char {
    char::from(if value < 10 {
        b'0' + value
    } else {
        b'a' + (value - 10)
    })
}

struct CloseRegistration<'a> {
    manager: &'a Manager,
    logical_env_id: &'a str,
}

impl Drop for CloseRegistration<'_> {
    fn drop(&mut self) {
        self.manager.end_close(self.logical_env_id);
    }
}

/// 一次在途请求的 RAII 计数；drop 时结算。
#[derive(Debug)]
pub struct RequestGuard {
    manager: Manager,
    logical_env_id: String,
    released: AtomicBool,
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        if self.released.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let mut in_flight = lock(&self.manager.inner.in_flight);
            let remaining = match in_flight.get_mut(&self.logical_env_id) {
                Some(count) => {
                    *count = count.saturating_sub(1);
                    *count
                }
                None => 0,
            };
            if remaining == 0 {
                in_flight.remove(&self.logical_env_id);
            }
        }
        self.manager.touch(&self.logical_env_id);
    }
}

/// 工作区写 lease（S4/S5 使用）。
#[derive(Debug)]
pub struct WorkspaceLease {
    manager: Manager,
    logical_env_id: String,
    released: AtomicBool,
}

impl Drop for WorkspaceLease {
    fn drop(&mut self) {
        if self.released.swap(true, Ordering::AcqRel) {
            return;
        }
        self.manager.release_write(&self.logical_env_id);
    }
}

impl std::fmt::Debug for Manager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Manager")
            .field("root", &self.inner.root)
            .field("idle_ms", &self.inner.idle_ms)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "lifecycle_test.rs"]
mod tests;
