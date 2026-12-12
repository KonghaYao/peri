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
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::actor::service::AcpSwarmService;
use crate::domain::{LogicalId, SwarmError};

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

struct Waiter {
    id: u64,
}

/// 队列位置守卫：等待 future 被丢弃（HTTP 断开、调用方取消）时立即移除自己，
/// 否则死条目会一直挡住后面的键。
struct QueueSpot {
    admission: Arc<LocalAdmission>,
    id: u64,
    waiting: bool,
}

impl QueueSpot {
    fn grant(&mut self) {
        self.waiting = false;
    }
}

impl Drop for QueueSpot {
    fn drop(&mut self) {
        if self.waiting {
            self.admission.leave(self.id);
        }
    }
}

#[derive(Default)]
struct AdmissionState {
    /// 键 → 持有名额的命令数；键集合大小才是容量口径。
    active: HashMap<String, usize>,
    queue: VecDeque<Waiter>,
    next_id: u64,
}

/// 目录级的冷键准入池。
pub(crate) struct LocalAdmission {
    capacity: usize,
    max_waiters: usize,
    wait_budget: Duration,
    state: Mutex<AdmissionState>,
    changed: Notify,
}

impl LocalAdmission {
    /// `capacity` 至少为 1：0 会让所有冷键永远无法初始化。
    pub(crate) fn new(capacity: usize, max_waiters: usize, wait_budget: Duration) -> Arc<Self> {
        Arc::new(Self {
            capacity: capacity.max(1),
            max_waiters,
            wait_budget,
            state: Mutex::new(AdmissionState::default()),
            changed: Notify::new(),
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
        let deadline = Instant::now() + self.wait_budget;
        let mut spot: Option<QueueSpot> = None;
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            // 先登记通知再复核队列，避免在两步之间错过一次名额释放。
            notified.as_mut().enable();
            {
                let mut state = self.state.lock();
                match &mut spot {
                    None => {
                        if state.claim_immediate(key, self.capacity) {
                            return Ok(self.permit(key));
                        }
                        if state.queue.len() >= self.max_waiters {
                            drop(state);
                            return Err(self.saturated(key));
                        }
                        let id = state.next_id;
                        state.next_id += 1;
                        state.queue.push_back(Waiter { id });
                        spot = Some(QueueSpot {
                            admission: Arc::clone(self),
                            id,
                            waiting: true,
                        });
                    }
                    Some(current) => {
                        let is_head = state.queue.front().is_some_and(|w| w.id == current.id);
                        if is_head && state.claim_queued(key, self.capacity) {
                            current.grant();
                            // 下一位可能已先于队首被唤醒并再次休眠。新队首若同键
                            // 或仍有空位，应立即重试，不必等到本次初始化结束。
                            let more = !state.queue.is_empty();
                            drop(state);
                            if more {
                                self.changed.notify_waiters();
                            }
                            return Ok(self.permit(key));
                        }
                    }
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(self.timed_out(key));
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                return Err(self.timed_out(key));
            }
        }
    }

    /// (持有名额的键数, 队列中的键数)。
    pub(crate) fn stats(&self) -> (usize, usize) {
        let state = self.state.lock();
        (state.active.len(), state.queue.len())
    }

    fn permit(self: &Arc<Self>, key: &str) -> AdmissionPermit {
        AdmissionPermit {
            admission: Arc::clone(self),
            key: key.to_owned(),
        }
    }

    fn release(&self, key: &str) {
        {
            let mut state = self.state.lock();
            if let Some(count) = state.active.get_mut(key) {
                *count -= 1;
                if *count == 0 {
                    state.active.remove(key);
                }
            }
        }
        self.changed.notify_waiters();
    }

    fn leave(&self, id: u64) {
        let removed = {
            let mut state = self.state.lock();
            match state.queue.iter().position(|waiter| waiter.id == id) {
                Some(position) => {
                    state.queue.remove(position);
                    true
                }
                None => false,
            }
        };
        if removed {
            // 离开的可能是队首；唤醒后继者重新竞争。队列有界，广播代价受限。
            self.changed.notify_waiters();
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

impl AdmissionState {
    /// 新到命令：同键直接共享；否则只有在队列为空且还有容量时占用新键。
    fn claim_immediate(&mut self, key: &str, capacity: usize) -> bool {
        if let Some(count) = self.active.get_mut(key) {
            *count += 1;
            return true;
        }
        if !self.queue.is_empty() {
            return false;
        }
        self.claim_new_key(key, capacity)
    }

    /// 队首等待者：同键共享，或容量已腾出时占用。
    fn claim_queued(&mut self, key: &str, capacity: usize) -> bool {
        if let Some(count) = self.active.get_mut(key) {
            *count += 1;
            self.queue.pop_front();
            return true;
        }
        if self.claim_new_key(key, capacity) {
            self.queue.pop_front();
            return true;
        }
        false
    }

    fn claim_new_key(&mut self, key: &str, capacity: usize) -> bool {
        if self.active.len() >= capacity {
            return false;
        }
        self.active.insert(key.to_owned(), 1);
        true
    }
}

impl AcpSwarmService {
    /// Install the keyed directory's cold-key admission pool.
    ///
    /// The directory calls this once per entry before publishing the executor;
    /// a later attempt is ignored because one executor serves one generation.
    pub(crate) fn install_admission(&self, admission: Arc<LocalAdmission>) {
        let _ = self.admission.set(admission);
    }

    /// A slot in the directory-wide cold-key pool.
    ///
    /// `None` means this executor is not directory-gated, or the key already has
    /// a live host: a saturated pool must never stop work on an established
    /// session. Control commands do not call this at all.
    pub(crate) async fn admit_cold_key(
        &self,
        logical_id: &LogicalId,
    ) -> Result<Option<AdmissionPermit>, SwarmError> {
        let Some(admission) = self.admission.get() else {
            return Ok(None);
        };
        if self.is_live(logical_id) {
            return Ok(None);
        }
        admission.acquire(logical_id.as_str()).await.map(Some)
    }
}
