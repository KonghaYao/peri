//! 单飞初始化：一个键同时只有一个初始化任务，等待者共享它的结果。
//!
//! 初始化任务由调用方通过 `spawn` 交给执行者的 [`ManagedTasks`]，因此等待它的
//! HTTP/ACP future 被丢弃不会撤销初始化；成功、失败、panic 和超时都广播给当前
//! 等待者。任务在登记计数归零之后才发布结果，`settle_unstarted_turns` 因此不会
//! 把一个刚结束的初始化误读成仍在执行的 turn。
//!
//! 超时只结束**等待者**的等待：任务继续跑完并写入结果，门随后回到 `Idle`/`Ready`。
//! 这样不会为了一次超时再启动第二个宿主，代价是一个卡死的初始化会让后续命令各自
//! 等到自己的预算（冷键准入队列按同一口径计量）。

use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::watch;

use crate::actor::service::handoff::ManagedTasks;
use crate::domain::SwarmError;
use crate::observability::LifecycleCounters;

/// 单命令等待共享初始化的默认上限（毫秒）。
pub(crate) const DEFAULT_INIT_WAIT_MS: u64 = 30_000;

/// 广播给等待者的结果；`Arc` 让多个等待者共享同一个错误值。
type Shared<T> = Result<T, Arc<SwarmError>>;

/// 任务结束后的发布回调（在 `ManagedTasks` 登记计数归零之后运行）。
pub(crate) type Publish<T> = Box<dyn FnOnce(Result<T, SwarmError>) + Send>;

/// 单个命令等待共享初始化的上限（503，可重试）。
#[must_use]
pub(crate) fn init_timeout_error() -> SwarmError {
    tracing::warn!("swarm session initialization did not finish within the caller budget");
    SwarmError::queue_unavailable("local_attach_admission").with_details(json!({
        "operation": "local_attach_admission",
        "reason": "local_admission_timeout",
        "retryable": true,
    }))
}

/// 初始化任务未留下结果就结束（panic 或运行时取消）。
#[must_use]
pub(crate) fn init_lost_error() -> SwarmError {
    tracing::warn!("swarm session initialization task terminated without a result");
    SwarmError::upstream_unavailable("local_init_task_lost")
}

enum GateState<T> {
    Idle,
    /// 只保留弱引用：任务 panic 或未发布就结束时，强引用随任务一起消失，
    /// 等待者据此看到关闭的通道。状态里再持有一个强引用会让通道永不关闭。
    Running(Weak<watch::Sender<Option<Shared<T>>>>),
    Ready(T),
}

/// 一代执行者的初始化门。
///
/// `cache_success` 为真时成功后停在 `Ready`（一次性的恢复事实），否则回到 `Idle`
/// 并把成功证明留给调用方自己的状态（例如已发布到 slot 的宿主）。
pub(crate) struct InitGate<T> {
    state: Mutex<GateState<T>>,
    /// 进程级等待计数；`None` 保持独立执行者（测试）的既有行为。
    counters: Option<LifecycleCounters>,
}

/// 一次 `run` 的等待区间；所有返回路径（成功、失败、超时）都会归零。
struct WaitGuard(Option<LifecycleCounters>);

impl WaitGuard {
    fn start(counters: &Option<LifecycleCounters>) -> Self {
        if let Some(counters) = counters {
            counters.init_wait_started();
        }
        Self(counters.clone())
    }
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if let Some(counters) = &self.0 {
            counters.init_wait_finished();
        }
    }
}

impl<T: Clone + Send + Sync + 'static> InitGate<T> {
    #[cfg(test)]
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(GateState::Idle),
            counters: None,
        })
    }

    /// 汇报到进程级 `waiting_init`；只观察等待者，不改变单飞语义。
    pub(crate) fn new_counted(counters: LifecycleCounters) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(GateState::Idle),
            counters: Some(counters),
        })
    }

    /// 加入或发起一次初始化。
    ///
    /// 第一个调用者创建任务并立即等待；后续调用者共享同一个 watch。
    pub(crate) async fn run<F, Fut, S>(
        self: &Arc<Self>,
        budget: Duration,
        cache_success: bool,
        start: F,
        spawn: S,
    ) -> Result<T, SwarmError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, SwarmError>> + Send + 'static,
        S: FnOnce(Fut, Publish<T>),
    {
        let _waiting = WaitGuard::start(&self.counters);
        let (receiver, leader) = {
            let mut state = self.state.lock();
            let running = match &*state {
                GateState::Ready(value) => return Ok(value.clone()),
                GateState::Running(sender) => sender.upgrade(),
                GateState::Idle => None,
            };
            if let Some(sender) = running {
                (sender.subscribe(), None)
            } else {
                // A lost publisher wakes its original receivers through channel
                // closure. A later caller must not inherit that dead flight.
                let (sender, receiver) = watch::channel(None);
                let sender = Arc::new(sender);
                *state = GateState::Running(Arc::downgrade(&sender));
                (receiver, Some(sender))
            }
        };
        if let Some(sender) = leader {
            let gate = Arc::clone(self);
            let publish: Publish<T> = Box::new(move |result| {
                complete(&gate, &sender, cache_success, result);
            });
            spawn(start(), publish);
        } else {
            // 加入者不启动任务，立刻释放闭包捕获的同键准入引用。
            drop(start);
        }
        wait(self, receiver, budget).await
    }

    /// 丢弃缓存与进行中的结果：下一次入口重新初始化。
    ///
    /// 进行中的任务仍会跑完并把宿主发布到执行者自己的 slot；这里只保证新入口
    /// 不会复用旧代次的恢复事实。
    pub(crate) fn reset(&self) {
        *self.state.lock() = GateState::Idle;
    }

    /// 测试与维护：当前是否停在 `Ready`。
    #[cfg(test)]
    pub(crate) fn is_ready(&self) -> bool {
        matches!(&*self.state.lock(), GateState::Ready(_))
    }
}

fn complete<T: Clone + Sync>(
    gate: &Arc<InitGate<T>>,
    sender: &Arc<watch::Sender<Option<Shared<T>>>>,
    cache_success: bool,
    result: Result<T, SwarmError>,
) {
    let shared: Shared<T> = result.map_err(Arc::new);
    let mut state = gate.state.lock();
    let current = match &*state {
        GateState::Running(current) => current.upgrade(),
        GateState::Ready(_) | GateState::Idle => None,
    };
    if let Some(current) = current {
        if current.same_channel(sender) {
            *state = match (&shared, cache_success) {
                (Ok(value), true) => GateState::Ready(value.clone()),
                _ => GateState::Idle,
            };
        }
    }
    drop(state);
    // 接收端可能已全部离开；没有订阅者时发送失败是正常的。
    let _ = sender.send(Some(shared));
}

async fn wait<T: Clone + Sync>(
    gate: &Arc<InitGate<T>>,
    mut receiver: watch::Receiver<Option<Shared<T>>>,
    budget: Duration,
) -> Result<T, SwarmError> {
    // 发起任务之后才加入的等待者会直接看到已发布的值。
    if let Some(value) = receiver.borrow_and_update().clone() {
        return decode(value);
    }
    match tokio::time::timeout(budget, receiver.changed()).await {
        Err(_) => Err(init_timeout_error()),
        Ok(Err(_)) => {
            reset_lost(gate);
            Err(init_lost_error())
        }
        Ok(Ok(())) => match receiver.borrow_and_update().clone() {
            Some(value) => decode(value),
            None => {
                reset_lost(gate);
                Err(init_lost_error())
            }
        },
    }
}

fn decode<T>(value: Shared<T>) -> Result<T, SwarmError> {
    value.map_err(|error| (*error).clone())
}

/// panic 或运行时取消留下关闭的通道：把这一代门复位，让下一次入口重试。
fn reset_lost<T>(gate: &Arc<InitGate<T>>) {
    let mut state = gate.state.lock();
    let closed = matches!(&*state, GateState::Running(sender) if sender.upgrade().is_none());
    if closed {
        *state = GateState::Idle;
    }
}

impl<T> std::fmt::Debug for InitGate<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match &*self.state.lock() {
            GateState::Idle => "idle",
            GateState::Running(_) => "running",
            GateState::Ready(_) => "ready",
        };
        formatter
            .debug_struct("InitGate")
            .field("state", &state)
            .finish()
    }
}

/// 把初始化任务挂到受管任务上：登记计数在发布结果之前归零。
pub(crate) fn spawn_init_task<T, Fut>(tasks: &Arc<ManagedTasks>, future: Fut, publish: Publish<T>)
where
    T: Send + 'static,
    Fut: Future<Output = Result<T, SwarmError>> + Send + 'static,
{
    drop(
        tasks.spawn_releasing(future, move |result: Result<T, SwarmError>| {
            publish(result);
        }),
    );
}

/// The scheduler owns the policy. The host task keeps this permit until it has
/// finished publishing or abandoning its slot, including after HTTP cancellation.
pub(crate) trait InitPermit: Send {}

#[async_trait::async_trait]
pub(crate) trait HostAdmission: Send + Sync {
    async fn reserve(self: Arc<Self>, key: &str) -> Result<Box<dyn InitPermit>, SwarmError>;
}

impl super::AcpSwarmService {
    pub(crate) fn install_admission(&self, admission: Arc<dyn HostAdmission>) {
        let _ = self.admission.set(admission);
    }

    pub(super) async fn admit_cold_key(
        &self,
        logical_id: &crate::domain::LogicalId,
    ) -> Result<Option<Box<dyn InitPermit>>, SwarmError> {
        let Some(admission) = self.admission.get() else {
            return Ok(None);
        };
        if self.is_live(logical_id) {
            return Ok(None);
        }
        Arc::clone(admission)
            .reserve(logical_id.as_str())
            .await
            .map(Some)
    }
}

#[cfg(test)]
#[path = "init_test.rs"]
mod init_test;
