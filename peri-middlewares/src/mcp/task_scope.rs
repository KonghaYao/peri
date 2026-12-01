//! Deployment-owned task lifecycle for work that may retain an MCP pool.

use std::collections::HashMap;
use std::fmt;
use std::fmt::{Debug, Formatter};
use std::future::Future;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::Weak;

use tokio::sync::Notify;
use tokio::task::AbortHandle;
use tokio_util::task::TaskTracker;

pub use peri_acp_types::ports::McpTaskShutdownReport;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum McpTaskKey {
    Initialize,
    OAuth(String),
    Reconnect(String),
    Subscription(String),
    /// 首次加载 attempt（plan 6.2）。`attempt` 是该 slot 内分配的序号：
    /// 单个 attempt 在受管任务中收尾，连接受 slot 生命周期约束。
    LoadAttempt {
        server: String,
        attempt: u64,
    },
    /// 宿主面按实例资源订阅（`McpPoolPort::subscribe_instance_resource` 的转发任务）。
    ///
    /// 与 [`Self::Subscription`]（配置驱动的 server 级订阅循环）分开：本键按**每次
    /// 订阅**登记（`sequence` 唯一化同一实例/URI 的多次订阅，取消是异步收口），
    /// 实例名用于实例移除 / 重连时按实例停止全部宿主订阅。
    InstanceStateSubscription {
        instance: String,
        uri: String,
        sequence: u64,
    },
    /// MCP Events 扩展的一条订阅循环（`poll` 或 `stream`，`events/stream` 是长请求）。
    ///
    /// 键不含 `arguments` / 投递方式：配置校验保证同一 server 内事件名唯一，
    /// 重连时 `setup_events` 会先按 server 前缀收口上一代任务。
    EventSubscription {
        server: String,
        name: String,
    },
    TaskStatus {
        server: String,
        task_id: String,
    },
    /// 会话级 MCP over ACP 发现（`server/discover` 握手 + 工具发现）。
    ///
    /// 会话关闭时按本键终止在建任务，避免连接在会话消失后仍提交进池。
    Acp {
        session_id: String,
        server_id: String,
    },
    SkillDiscovery {
        server: String,
        session: String,
        registry: usize,
        /// Concrete connection identity; the task retains its Arc until joined.
        handle: usize,
    },
    Control(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnerPhase {
    Open,
    Closing,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskPhase {
    Running,
    Stopping,
}

#[derive(Default)]
struct Completion {
    done: AtomicBool,
    notify: Notify,
}

impl Completion {
    fn new() -> Self {
        Self {
            done: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    fn finish(&self) {
        self.done.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    async fn wait(&self) {
        while !self.done.load(Ordering::Acquire) {
            let notified = self.notify.notified();
            if self.done.load(Ordering::Acquire) {
                break;
            }
            notified.await;
        }
    }
}

struct TaskRecord {
    generation: u64,
    phase: TaskPhase,
    /// `None` only while the record is a placeholder: the admission path
    /// registers the task before `TaskTracker::spawn` hands out a handle.
    abort: Option<AbortHandle>,
    completion: Arc<Completion>,
}

struct McpTaskState {
    phase: OwnerPhase,
    next_generation: u64,
    records: HashMap<McpTaskKey, Vec<TaskRecord>>,
    /// Admissions that published a placeholder record but have not finished
    /// spawning/backfilling yet. `shutdown` waits for this to reach zero before
    /// closing the tracker, otherwise `tracker.wait()` could return before such
    /// a task exists and the task would never be joined.
    pending_admissions: usize,
}

struct McpTaskInner {
    state: Mutex<McpTaskState>,
    tracker: TaskTracker,
    /// Wakes `shutdown` when `pending_admissions` drops to zero.
    admissions_idle: Notify,
}

/// Sole deployment-held owner. Intentionally not Clone.
pub struct McpTaskOwner {
    inner: Option<Arc<McpTaskInner>>,
}

impl Debug for McpTaskOwner {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpTaskOwner")
            .finish_non_exhaustive()
    }
}

/// Weak task admission handle held by the pool and callbacks.
#[derive(Clone)]
pub struct McpTaskSpawner {
    inner: Weak<McpTaskInner>,
}

impl Debug for McpTaskSpawner {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("McpTaskSpawner")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TaskAdmissionError {
    #[error("MCP task owner is closed")]
    OwnerClosed,
    #[error("MCP task key is already active")]
    DuplicateKey,
}

/// Legacy alias retained for static MCP call sites.
pub type McpTaskScopeClosed = TaskAdmissionError;

struct CompletionGuard {
    key: McpTaskKey,
    generation: u64,
    completion: Arc<Completion>,
    inner: Weak<McpTaskInner>,
}

impl Drop for CompletionGuard {
    fn drop(&mut self) {
        // Detach this generation before publishing completion: a waiter that
        // observes "done" must not still find the generation registered. The
        // record (and its abort handle) is dropped after the state lock.
        let removed = self.inner.upgrade().and_then(|inner| {
            let mut state = inner.state.lock().expect("MCP task state poisoned");
            let mut removed = None;
            let empty = if let Some(records) = state.records.get_mut(&self.key) {
                if let Some(index) = records
                    .iter()
                    .position(|record| record.generation == self.generation)
                {
                    removed = Some(records.swap_remove(index));
                }
                records.is_empty()
            } else {
                false
            };
            if empty {
                state.records.remove(&self.key);
            }
            removed
        });
        drop(removed);
        self.completion.finish();
    }
}

/// Counts an admission from placeholder registration until `spawn` returns.
///
/// The task does not exist in the tracker for the whole span, so `shutdown`
/// must not treat an empty tracker as "everything joined": it waits for
/// `pending_admissions` to reach zero before `tracker.close()`/`wait()`. The
/// guard lives until the abort handle is backfilled and is dropped on
/// unwinding too, so a panicking admission cannot strand `shutdown`.
struct AdmissionGuard {
    inner: Arc<McpTaskInner>,
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        let idle = {
            let mut state = self.inner.state.lock().expect("MCP task state poisoned");
            debug_assert!(
                state.pending_admissions > 0,
                "MCP admission counter underflow"
            );
            state.pending_admissions -= 1;
            state.pending_admissions == 0
        };
        // `notify_waiters` does not need the state lock; waiting shutdown
        // re-checks the counter after being woken.
        if idle {
            self.inner.admissions_idle.notify_waiters();
        }
    }
}

impl McpTaskOwner {
    #[must_use]
    pub fn new() -> (Self, McpTaskSpawner) {
        let inner = Arc::new(McpTaskInner {
            state: Mutex::new(McpTaskState {
                phase: OwnerPhase::Open,
                next_generation: 1,
                records: HashMap::new(),
                pending_admissions: 0,
            }),
            tracker: TaskTracker::new(),
            admissions_idle: Notify::new(),
        });
        (
            Self {
                inner: Some(inner.clone()),
            },
            McpTaskSpawner {
                inner: Arc::downgrade(&inner),
            },
        )
    }

    pub fn begin_shutdown(&self) {
        if let Some(inner) = self.inner.as_ref() {
            let mut state = inner.state.lock().expect("MCP task state poisoned");
            if state.phase == OwnerPhase::Open {
                state.phase = OwnerPhase::Closing;
            }
        }
    }

    pub async fn shutdown(&mut self) -> McpTaskShutdownReport {
        let Some(inner) = self.inner.as_ref().cloned() else {
            return McpTaskShutdownReport::Complete;
        };
        self.begin_shutdown();
        abort_all(&inner);
        // An admission that passed the phase check before `begin_shutdown` may
        // still be between publishing its placeholder record and spawning the
        // task. Closing the tracker first would let `wait()` return before that
        // task exists; the backfill would abort it later, but with `shutdown()`
        // already past the join point the task would never be joined. Wait for
        // in-flight admissions to finish spawning and aborting before closing.
        loop {
            let notified = inner.admissions_idle.notified();
            if inner
                .state
                .lock()
                .expect("MCP task state poisoned")
                .pending_admissions
                == 0
            {
                break;
            }
            notified.await;
        }
        inner.tracker.close();
        inner.tracker.wait().await;
        let mut state = inner.state.lock().expect("MCP task state poisoned");
        state.phase = OwnerPhase::Closed;
        state.records.clear();
        McpTaskShutdownReport::Complete
    }

    #[cfg(test)]
    pub(crate) fn active_count(&self) -> usize {
        self.inner
            .as_ref()
            .map(|inner| {
                inner
                    .state
                    .lock()
                    .expect("MCP task state poisoned")
                    .records
                    .values()
                    .map(Vec::len)
                    .sum()
            })
            .unwrap_or_default()
    }
}

impl Drop for McpTaskOwner {
    fn drop(&mut self) {
        // Best-effort fallback only: synchronous `Drop` aborts records already
        // registered in the tracker, but cannot wait for in-flight admissions or
        // join the aborted tasks. `shutdown()` is the complete contract path:
        // it waits for admissions and for `tracker.wait()` before reporting.
        if let Some(inner) = self.inner.take() {
            {
                let mut state = inner.state.lock().expect("MCP task state poisoned");
                if state.phase == OwnerPhase::Open {
                    state.phase = OwnerPhase::Closing;
                    inner.tracker.close();
                }
            }
            abort_all(&inner);
        }
    }
}

#[async_trait::async_trait]
impl peri_acp_types::ports::McpTaskOwnerPort for McpTaskOwner {
    fn begin_shutdown(&self) {
        McpTaskOwner::begin_shutdown(self);
    }

    async fn shutdown(&mut self) -> McpTaskShutdownReport {
        McpTaskOwner::shutdown(self).await
    }
}

impl McpTaskSpawner {
    pub(crate) fn closed() -> Self {
        Self { inner: Weak::new() }
    }

    pub fn spawn<F>(&self, key: McpTaskKey, future: F) -> Result<(), TaskAdmissionError>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let inner = self
            .inner
            .upgrade()
            .ok_or(TaskAdmissionError::OwnerClosed)?;
        // Admission is a two-step registration: publish a placeholder record
        // (without an abort handle) so the key already reads as in-flight to
        // `abort_all` / `stop_key`, then backfill the handle after spawning.
        let (generation, completion) = {
            let mut state = inner.state.lock().expect("MCP task state poisoned");
            if state.phase != OwnerPhase::Open {
                return Err(TaskAdmissionError::OwnerClosed);
            }
            // Completed generations are deregistered by their guard, so any record
            // still under this key represents an in-flight task.
            if state.records.contains_key(&key) {
                return Err(TaskAdmissionError::DuplicateKey);
            }
            let generation = state.next_generation;
            state.next_generation = state.next_generation.wrapping_add(1).max(1);
            let completion = Arc::new(Completion::new());
            state
                .records
                .entry(key.clone())
                .or_default()
                .push(TaskRecord {
                    generation,
                    phase: TaskPhase::Running,
                    abort: None,
                    completion: completion.clone(),
                });
            // Registered under the same lock as the phase check: once
            // `shutdown` observes `Closing`, every admission it must wait for
            // is already counted.
            state.pending_admissions += 1;
            (generation, completion)
        };
        // Constructed synchronously before spawn and captured initialized. An
        // abort before first poll still drops it and settles completion.
        let guard = CompletionGuard {
            key: key.clone(),
            generation,
            completion,
            inner: Arc::downgrade(&inner),
        };
        // The admission stays pending until the abort handle is backfilled, so
        // `shutdown` cannot close the tracker between placeholder registration
        // and `tracker.spawn` and then skip joining this task. Unwinding also
        // releases it through `Drop`.
        let _admission = AdmissionGuard {
            inner: inner.clone(),
        };
        #[cfg(test)]
        admission_pause::park_if_installed();
        // Never hold `state` across this call: during runtime shutdown
        // `Handle::spawn` cancels the new task synchronously on *this* thread and
        // drops the future inline, so `CompletionGuard::drop` re-enters the same
        // mutex and would deadlock forever.
        let join = inner.tracker.spawn(async move {
            let _completion_guard = guard;
            future.await;
        });
        let abort = join.abort_handle();
        drop(join);
        // Backfill the abort handle. The record is looked up by generation because
        // the task may already have finished (guard removed the placeholder) or a
        // concurrent shutdown may have cleared the registry; both cases must abort
        // so the task cannot escape `abort_all` / `tracker.close()`.
        let stopping = {
            let mut state = inner.state.lock().expect("MCP task state poisoned");
            let record = state.records.get_mut(&key).and_then(|records| {
                records
                    .iter_mut()
                    .find(|record| record.generation == generation)
            });
            match record {
                Some(record) => {
                    record.abort = Some(abort.clone());
                    record.phase == TaskPhase::Stopping
                }
                None => true,
            }
        };
        if stopping {
            abort.abort();
        }
        Ok(())
    }

    pub async fn stop_key(&self, key: &McpTaskKey) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let controls: Vec<_> = {
            let mut state = inner.state.lock().expect("MCP task state poisoned");
            let Some(records) = state.records.get_mut(key) else {
                return;
            };
            records
                .iter_mut()
                .map(|record| {
                    record.phase = TaskPhase::Stopping;
                    (record.abort.clone(), record.completion.clone())
                })
                .collect()
        };
        for (abort, _) in &controls {
            if let Some(abort) = abort {
                abort.abort();
            }
        }
        // Placeholder records have no abort handle yet, but their completion is
        // already created: the admission path settles it once the task is spawned
        // and aborted, so waiting here cannot miss a generation.
        for (_, completion) in controls {
            completion.wait().await;
        }
        // The guard detaches each generation before finishing its completion, so
        // no key-wide removal is needed here. Deleting the key after waiting
        // would also race a same-key generation spawned in the meantime.
    }

    /// 停止某实例的全部宿主面资源订阅（实例移除 / 重连路径调用）。
    ///
    /// 宿主订阅句柄持有 `Subscription`（保活 client 传输），因此这些路径必须先于
    /// 「关闭连接 / 换代」收口它们——与配置驱动订阅循环（[`McpTaskKey::Subscription`]）
    /// 的停止点同序。订阅任务自身在连接关闭时也会自然结束；本方法消除的正是
    /// 「关闭先于订阅收口」的窗口。
    pub(crate) async fn stop_server_discovery(&self, server: &str) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let keys: Vec<_> = inner
            .state
            .lock()
            .expect("MCP task state poisoned")
            .records
            .keys()
            .filter(|key| matches!(key,McpTaskKey::SkillDiscovery{server:name,..} if name==server))
            .cloned()
            .collect();
        for key in keys {
            self.stop_key(&key).await;
        }
    }
    /// 停止某个 server 的全部首次加载 attempt（close / stop 路径调用）。
    pub(crate) async fn stop_load_attempts(&self, server: &str) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let keys: Vec<McpTaskKey> = inner
            .state
            .lock()
            .expect("MCP task state poisoned")
            .records
            .keys()
            .filter(
                |key| matches!(key, McpTaskKey::LoadAttempt { server: name, .. } if name == server),
            )
            .cloned()
            .collect();
        for key in keys {
            self.stop_key(&key).await;
        }
    }

    pub(crate) async fn stop_instance_resource_subscriptions(&self, instance: &str) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let keys: Vec<McpTaskKey> = inner
            .state
            .lock()
            .expect("MCP task state poisoned")
            .records
            .keys()
            .filter(|key| {
                matches!(
                    key,
                    McpTaskKey::InstanceStateSubscription { instance: name, .. } if name == instance
                )
            })
            .cloned()
            .collect();
        for key in keys {
            self.stop_key(&key).await;
        }
    }

    /// 停止某 server 的全部事件订阅循环（连接停止 / 关闭 / 重连前调用）。
    pub(crate) async fn stop_server_event_subscriptions(&self, server: &str) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let keys: Vec<McpTaskKey> = inner
            .state
            .lock()
            .expect("MCP task state poisoned")
            .records
            .keys()
            .filter(
                |key| matches!(key, McpTaskKey::EventSubscription { server: name, .. } if name == server),
            )
            .cloned()
            .collect();
        for key in keys {
            self.stop_key(&key).await;
        }
    }
}

fn abort_all(inner: &McpTaskInner) {
    let aborts: Vec<_> = inner
        .state
        .lock()
        .expect("MCP task state poisoned")
        .records
        .values_mut()
        .flatten()
        .filter(|record| record.phase == TaskPhase::Running)
        .map(|record| {
            record.phase = TaskPhase::Stopping;
            record.abort.clone()
        })
        .collect();
    for abort in aborts.into_iter().flatten() {
        abort.abort();
    }
}

#[cfg(test)]
mod admission_pause {
    //! Test-only rendezvous between placeholder registration and `tracker.spawn`.
    //!
    //! Installed per thread, so parallel tests cannot affect each other and the
    //! release build carries no hook at all.

    use std::sync::{Arc, Condvar, Mutex};

    pub(super) struct Pause {
        released: Mutex<bool>,
        wake: Condvar,
    }

    impl Pause {
        pub(super) fn new() -> Arc<Self> {
            Arc::new(Self {
                released: Mutex::new(false),
                wake: Condvar::new(),
            })
        }

        pub(super) fn release(&self) {
            *self.released.lock().expect("admission pause poisoned") = true;
            self.wake.notify_all();
        }

        fn park(&self) {
            let mut released = self.released.lock().expect("admission pause poisoned");
            while !*released {
                released = self.wake.wait(released).expect("admission pause poisoned");
            }
        }
    }

    thread_local! {
        static INSTALLED: std::cell::RefCell<Option<Arc<Pause>>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn install(pause: Option<Arc<Pause>>) {
        INSTALLED.with(|slot| *slot.borrow_mut() = pause);
    }

    pub(super) fn park_if_installed() {
        let pause = INSTALLED.with(|slot| slot.borrow().clone());
        if let Some(pause) = pause {
            pause.park();
        }
    }
}

#[cfg(test)]
#[path = "task_scope_test.rs"]
mod tests;
