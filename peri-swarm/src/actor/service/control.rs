//! 控制归属：turn 准入、运行 slot、取消收据与 steer 目标。
//!
//! 所有控制命令都在持有整轮的会话执行者内裁决：cancel 只向受理时观察到的
//! `request_id` 下发，steer 只把准入时的 turn 交给 handoff，审批身份仍由
//! `ItemLog` 的 `request_id + turn_request_id` 绑定。`admission` 同时串行
//! `claim_turn`、slot 发布和“未启动 turn 的取消”，因此二者只有一个生效；
//! 它只覆盖这些短窗口，不覆盖模型等待。
//!
//! slot 属于一个 [`SessionRuntime`]（一个宿主代次），宿主替换会换一个新的
//! gate，旧 turn 的迟到终态或取消目标无法命中新 turn。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{watch, Mutex as AsyncMutex};

use super::super::vault_mount::VaultHold;
use crate::observability::LifecycleCounters;

/// 当前运行 turn 的身份；`Some` 表示该 turn 独占会话。
#[derive(Clone, Debug)]
pub(crate) struct TurnSlot {
    pub(crate) request_id: String,
    pub(crate) started_at: String,
    pub(crate) steer_holds: Vec<Arc<VaultHold>>,
}

/// 一个宿主代次内所有控制命令的唯一裁决点。
pub(crate) struct TurnGate {
    /// 串行准入检查、`claim_turn` 与 slot 发布；不覆盖模型等待。
    admission: Arc<AsyncMutex<()>>,
    /// 已发布（运行中）的 turn；只有 turn 执行者写入终态。
    slot: watch::Sender<Option<TurnSlot>>,
    /// 串行一次 steer 的预留、入队、派发与回滚。宿主按 enqueue 顺序启动
    /// queued run，而 reader 认领最早的未决 generation，所以预留顺序必须
    /// 等于入队顺序；这把锁也保证“准入后 turn 被替换”的检查与派发原子。
    steer: Arc<AsyncMutex<()>>,
    /// 已送达但未确认终态的取消：`inputId -> 受理时的目标 requestId`。
    /// 仅内存有效；宿主代次结束即随 gate 丢弃，重试无法命中后来的 turn。
    cancels: Mutex<HashMap<String, String>>,
    /// 进程级运行 turn 计数；Mini 与 Cluster 同源。
    counters: Option<LifecycleCounters>,
}

impl TurnGate {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::with_counters(None)
    }

    /// 汇报到进程级 `active_turns`；gate 被整体丢弃时未终态的 turn 也归零。
    pub(crate) fn new_counted(counters: LifecycleCounters) -> Self {
        Self::with_counters(Some(counters))
    }

    fn with_counters(counters: Option<LifecycleCounters>) -> Self {
        let (slot, _receiver) = watch::channel(None);
        Self {
            admission: Arc::new(AsyncMutex::new(())),
            slot,
            steer: Arc::new(AsyncMutex::new(())),
            cancels: Mutex::new(HashMap::new()),
            counters,
        }
    }

    /// 转向准入锁；调用方在释放后才等待模型或派发。
    pub(crate) fn admission(&self) -> &Arc<AsyncMutex<()>> {
        &self.admission
    }

    /// 转向 steer 锁；同一 turn 的预留顺序必须与 enqueue 顺序一致。
    pub(crate) fn steer(&self) -> &Arc<AsyncMutex<()>> {
        &self.steer
    }

    /// 观察 slot 变化（cancel 等待终态、关闭时的停止等待）。
    pub(crate) fn subscribe(&self) -> watch::Receiver<Option<TurnSlot>> {
        self.slot.subscribe()
    }

    pub(crate) fn slot(&self) -> Option<TurnSlot> {
        self.slot.borrow().clone()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.slot.borrow().is_some()
    }

    /// 发布由 `claim_turn` 取得的 turn；调用方必须持有 [`Self::admission`]。
    pub(crate) fn publish(&self, slot: TurnSlot) {
        let was_idle = self.slot.send_replace(Some(slot)).is_none();
        if was_idle {
            self.turn_started();
        }
    }

    /// 只清除指定 turn 的 slot：迟到的旧 lease 不得释放后来的 turn。
    pub(crate) fn clear_if(&self, request_id: &str) -> bool {
        // Compare and remove under one watch write lock. A second late
        // completion must not clear a newer slot or decrement the gauge again.
        let cleared = self.slot.send_if_modified(|slot| {
            if slot.as_ref().is_none_or(|s| s.request_id != request_id) {
                return false;
            }
            *slot = None;
            true
        });
        if !cleared {
            return false;
        }
        self.forget_target(request_id);
        self.turn_finished();
        true
    }

    /// 清除当前 slot（无指定目标的关闭路径与测试用）。
    #[cfg(test)]
    pub(crate) fn clear(&self) {
        if let Some(target) = self.current_target() {
            self.clear_if(&target);
        }
    }

    fn turn_started(&self) {
        if let Some(counters) = &self.counters {
            counters.turn_started();
        }
    }

    fn turn_finished(&self) {
        if let Some(counters) = &self.counters {
            counters.turn_finished();
        }
    }

    pub(crate) fn current_target(&self) -> Option<String> {
        self.slot
            .borrow()
            .as_ref()
            .map(|slot| slot.request_id.clone())
    }

    pub(crate) fn is_current(&self, request_id: &str) -> bool {
        self.current_target().as_deref() == Some(request_id)
    }

    /// 记录一个已送达取消的目标；目标已离开 slot 时只清理旧条目。
    pub(crate) fn note_cancel(&self, input_id: &str, target: &str) {
        let mut cancels = self.cancels.lock();
        if self.is_current(target) {
            cancels.insert(input_id.to_owned(), target.to_owned());
        } else {
            cancels.remove(input_id);
        }
    }

    /// 重发前读取取消目标；只返回仍然当前的目标。
    pub(crate) fn cancel_target(&self, input_id: &str) -> Option<String> {
        let mut cancels = self.cancels.lock();
        let target = cancels.get(input_id).cloned()?;
        if self.is_current(&target) {
            return Some(target);
        }
        cancels.remove(input_id);
        None
    }

    pub(crate) fn forget_cancel(&self, input_id: &str) {
        self.cancels.lock().remove(input_id);
    }

    /// 等待 `target` 离开 slot；超时返回 `false`（取消仍视为已送达）。
    pub(crate) async fn wait_closed(&self, target: &str, timeout: Duration) -> bool {
        let mut receiver = self.slot.subscribe();
        let closed = |slot: &Option<TurnSlot>| {
            slot.as_ref()
                .is_none_or(|slot| slot.request_id.as_str() != target)
        };
        if closed(&receiver.borrow()) {
            return true;
        }
        let waited = tokio::time::timeout(timeout, receiver.wait_for(closed)).await;
        matches!(waited, Ok(Ok(_)))
    }

    /// 把 Vault steer 保活挂到指定 slot；slot 不匹配时不接收，由调用方改挂
    /// 到 Turn 级保活或回滚释放。
    pub(crate) fn retain_steer_hold(&self, request_id: &str, hold: &Arc<VaultHold>) -> bool {
        self.slot.send_if_modified(|slot| {
            let Some(slot) = slot.as_mut().filter(|slot| slot.request_id == request_id) else {
                return false;
            };
            slot.steer_holds.push(Arc::clone(hold));
            true
        })
    }

    fn forget_target(&self, target: &str) {
        self.cancels.lock().retain(|_, bound| bound != target);
    }
}

impl Drop for TurnGate {
    fn drop(&mut self) {
        // A generation can be dropped with a running turn (process exit, host
        // loss); that turn will never finish, so the gauge must not keep it.
        if self.slot.borrow().is_some() {
            self.turn_finished();
        }
    }
}
