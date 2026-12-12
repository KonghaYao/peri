//! 唯一键洪峰的有界 FIFO 准入。
//!
//! 目录共享一个准入池：同时初始化的键数有上限，超出的键按到达顺序排队；队列也
//! 有上限，再多的冷键命令立即收到 503。名额按**键**计数——同一键的并发命令
//! （例如 create 与紧随其后的输入）共享同一个名额，不会互相挤占容量。
//!
//! 只有「还没有可直接使用的宿主」的工作命令取名额；控制命令（取消、审批答复）
//! 和已有宿主的命令不进入这里。等待者放弃或超时会立即归还队列位置，释放名额时
//! 按 FIFO 唤醒下一个可授予的等待者。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::json;
use tokio::sync::watch;

use crate::actor::service::{AcpSwarmService, HostAdmission, InitPermit};
use crate::domain::SwarmError;

/// 一个键在准入池中的占用；drop 时归还名额并唤醒队列。
pub(crate) struct AdmissionPermit {
    admission: Arc<LocalAdmission>,
    key: String,
}

impl Drop for AdmissionPermit {
    fn drop(&mut self) {
        self.admission.release(&self.key);
    }
}

impl std::fmt::Debug for AdmissionPermit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdmissionPermit")
            .field("key", &self.key)
            .finish()
    }
}

/// 同一键的所有排队者只占一个 FIFO 位置。释放前一个名额时为整组预留许可，
/// 再一次唤醒该组，避免唤醒顺序影响 FIFO，也不用广播给不相关的键。
struct PendingKey {
    key: String,
    callers: usize,
    ready: watch::Sender<()>,
}

#[derive(Default)]
struct AdmissionState {
    active: HashMap<String, usize>,
    queue: VecDeque<PendingKey>,
    closed: bool,
}

/// 目录级的冷键准入池。
pub(crate) struct LocalAdmission {
    capacity: usize,
    max_waiters: usize,
    wait_budget: Duration,
    state: Mutex<AdmissionState>,
}

impl LocalAdmission {
    /// `capacity` 至少为 1：0 会让所有冷键永远无法初始化。
    pub(crate) fn new(capacity: usize, max_waiters: usize, wait_budget: Duration) -> Arc<Self> {
        Arc::new(Self {
            capacity: capacity.max(1),
            max_waiters,
            wait_budget,
            state: Mutex::new(AdmissionState::default()),
        })
    }

    /// 取得 `key` 的名额；同一键的并发命令共享名额。
    ///
    /// 队列满时立即返回 `local_admission_saturated`；等待超过预算返回
    /// `local_admission_timeout`。两种情况都不改变任何目录或持久状态。
    pub(crate) async fn acquire(
        self: &Arc<Self>,
        key: &str,
    ) -> Result<AdmissionPermit, SwarmError> {
        let pending = {
            let mut state = self.state.lock();
            if state.closed {
                return Err(AcpSwarmService::generation_closed());
            }
            if let Some(count) = state.active.get_mut(key) {
                *count += 1;
                None
            } else if state.active.len() < self.capacity {
                state.active.insert(key.to_owned(), 1);
                None
            } else if let Some(group) = state.queue.iter_mut().find(|group| group.key == key) {
                group.callers += 1;
                Some(group.ready.subscribe())
            } else if state.queue.len() < self.max_waiters {
                let (ready, waiter) = watch::channel(());
                state.queue.push_back(PendingKey {
                    key: key.to_owned(),
                    callers: 1,
                    ready,
                });
                Some(waiter)
            } else {
                drop(state);
                return Err(self.saturated(key));
            }
        };
        // 同一个守卫覆盖排队、已获准但尚未被唤醒、执行三个阶段。
        let permit = AdmissionPermit {
            admission: Arc::clone(self),
            key: key.to_owned(),
        };
        if let Some(mut pending) = pending {
            match tokio::time::timeout(self.wait_budget, pending.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(AcpSwarmService::generation_closed()),
                Err(_) => return Err(self.timed_out(key)),
            }
        }
        Ok(permit)
    }

    /// (持有名额的键数, 队列中的键数)。
    pub(crate) fn stats(&self) -> (usize, usize) {
        let state = self.state.lock();
        (state.active.len(), state.queue.len())
    }

    /// 关闭时唤醒所有未获准的调用方；活动名额由已登记的任务归还。
    pub(crate) fn close(&self) {
        let queued = {
            let mut state = self.state.lock();
            state.closed = true;
            std::mem::take(&mut state.queue)
        };
        drop(queued);
    }

    fn release(&self, key: &str) {
        let mut state = self.state.lock();
        if let Some(count) = state.active.get_mut(key) {
            *count -= 1;
            if *count == 0 {
                state.active.remove(key);
                if let Some(group) = state.queue.pop_front() {
                    state.active.insert(group.key, group.callers);
                    drop(state);
                    // 所有接收者都已取消时，最后一位的 Drop 会转交名额。
                    group.ready.send_replace(());
                }
            }
        } else if let Some(index) = state.queue.iter().position(|group| group.key == key) {
            state.queue[index].callers -= 1;
            if state.queue[index].callers == 0 {
                state.queue.remove(index);
            }
        }
    }

    fn saturated(&self, key: &str) -> SwarmError {
        tracing::warn!(
            logical_id = key,
            max_initializing = self.capacity,
            max_waiters = self.max_waiters,
            "local key admission is saturated"
        );
        SwarmError::queue_unavailable("local_attach_admission").with_details(json!({
            "operation": "local_attach_admission",
            "reason": "local_admission_saturated",
            "retryable": true,
            "logicalId": key,
            "maxInitializing": self.capacity,
            "maxWaiters": self.max_waiters,
        }))
    }

    fn timed_out(&self, key: &str) -> SwarmError {
        tracing::warn!(
            logical_id = key,
            budget_ms = u64::try_from(self.wait_budget.as_millis()).unwrap_or(u64::MAX),
            "local key admission did not grant a slot within the caller budget"
        );
        SwarmError::queue_unavailable("local_attach_admission").with_details(json!({
            "operation": "local_attach_admission",
            "reason": "local_admission_timeout",
            "retryable": true,
            "logicalId": key,
        }))
    }
}

impl InitPermit for AdmissionPermit {}

#[async_trait::async_trait]
impl HostAdmission for LocalAdmission {
    async fn reserve(self: Arc<Self>, key: &str) -> Result<Box<dyn InitPermit>, SwarmError> {
        Ok(Box::new(self.acquire(key).await?))
    }
}
