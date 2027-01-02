use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use parking_lot::Mutex;
use peri_acp_types::messages::MessageId;
use peri_acp_types::session::MessageQueue;
use peri_acp_types::tasks::{TaskManager, TaskRegistrations};

#[derive(Default)]
pub(crate) struct SessionActivation {
    /// 恢复准备和执行准入共用这把短锁。
    pub(crate) preparation: tokio::sync::Mutex<()>,
    pub(crate) listener_started: AtomicBool,
    state: Mutex<Activation>,
}

#[derive(Default)]
struct Activation {
    enabled: bool,
    stopped: bool,
    /// 此次准入已取得的 MQ 身份。后到的输入有自己的执行资格。
    inputs: Arc<[MessageId]>,
    blocked: HashSet<MessageId>,
    detached: Arc<TaskRegistrations>,
}

impl Activation {
    fn has_new_input(&self, ids: &[MessageId]) -> bool {
        ids.iter().any(|id| !self.blocked.contains(id))
    }
}

impl SessionActivation {
    pub(crate) fn allow(&self) {
        let mut state = self.state.lock();
        state.stopped = false;
        state.enabled = true;
        state.blocked.clear();
    }

    /// 由持有会话锁的准入方与本轮取消令牌一起发布。
    pub(crate) fn admit(&self, inputs: Arc<[MessageId]>) {
        let mut state = self.state.lock();
        // 上轮已经移交的内容不会再次进入 MQ。只在准入锁下缩减抑制范围，
        // 防止并发返回的旧查询遗漏刚被 Stop 撤销的身份。
        state.blocked.retain(|id| inputs.contains(id));
        state.inputs = inputs;
        if state.stopped {
            state.stopped = false;
            state.enabled = true;
        }
    }

    pub(crate) fn inputs(&self) -> Arc<[MessageId]> {
        Arc::clone(&self.state.lock().inputs)
    }

    pub(crate) fn suppress(&self) {
        self.stop_turn(None);
    }

    pub(crate) fn stop_turn(&self, registrations: Option<TaskRegistrations>) {
        let mut state = self.state.lock();
        if let Some(earlier) = registrations {
            state.detached = Arc::new(earlier);
        }
        state.stopped = true;
        state.enabled = false;
        let inputs = Arc::clone(&state.inputs);
        state.blocked.extend(inputs.iter().copied());
    }

    pub(crate) fn pending_turn_delivery(&self, tasks: &dyn TaskManager) -> bool {
        let earlier = Arc::clone(&self.state.lock().detached);
        tasks.expects_delivery_except(&earlier)
    }

    /// 恢复旧执行不得清除已提交的 Stop。
    pub(crate) fn try_allow(&self) -> bool {
        let mut state = self.state.lock();
        if state.stopped {
            return false;
        }
        state.enabled = true;
        state.blocked.clear();
        true
    }

    pub(crate) fn pause_failed_child_recovery(&self) {
        self.state.lock().enabled = false;
    }

    pub(crate) fn is_allowed(&self) -> bool {
        self.state.lock().enabled
    }

    pub(crate) fn user_stopped(&self) -> bool {
        self.state.lock().stopped
    }

    pub(crate) fn record_failed_attempt(&self) {
        let mut state = self.state.lock();
        let inputs = Arc::clone(&state.inputs);
        state.blocked.extend(inputs.iter().copied());
    }

    /// 失败和 Stop 都只结清本轮准入身份。MQ 仍保存正文供下一次有效执行选取。
    pub(crate) fn eligible(&self, ids: &[MessageId]) -> bool {
        let state = self.state.lock();
        (state.enabled || state.stopped) && state.has_new_input(ids)
    }

    /// 定时批准可以先于监听器启用，但不能重试已由监听器准入并失败的同一批输入。
    pub(crate) fn eligible_for_schedule(&self, ids: &[MessageId]) -> bool {
        self.state.lock().has_new_input(ids)
    }

    pub(crate) async fn can_activate(&self, queue: &MessageQueue) -> Result<bool, anyhow::Error> {
        let ids = queue.activation_ids().await?;
        Ok(self.eligible(&ids))
    }
}

#[cfg(test)]
#[path = "activation_test.rs"]
mod tests;
