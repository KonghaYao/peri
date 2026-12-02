//! 环境身份的提交代际与在途任务结算。
//!
//! 每次绑定写入（reserve 提交、ensure 补写、start commit）都在 own 任务里执行：
//! 任务先取得该环境的提交锁，再校验登记时的代际仍是当前代际，然后才允许改动内存
//! 状态或调用 [`BindingsStore`] 的 inline 写入。close 在持有提交锁时递增代际
//! （tombstone）再 `forget`；此后才拿到锁的提交任务一律放弃，因此不会把旧绑定
//! 写回内存或磁盘。
//!
//! close 只等待**已经开始执行**的提交任务：它们要么完成，要么在拿到锁后看到新代际
//! 而放弃。尚未被调度执行的任务不持有身份、worker 或锁，代际已使其失效，close
//! 不等待一个不在运行的 future 被调度；否则在 current-thread runtime 上会把删除
//! 卡在永远不会推进的任务上。等待用 oneshot 结算，close 被取消时不会留下悬挂的
//! 表锁（提交锁在 close 的第二次获取时才持有）。

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

use super::*;

/// 提交任务返回的装箱 future；避免为闭包引入 `async-trait`。
pub(super) type CommitFuture<T> = Pin<Box<dyn Future<Output = Result<T, SwarmError>> + Send>>;

/// 每个环境的提交代际与在途任务登记。
#[derive(Debug, Default)]
pub(super) struct Commits {
    state: Mutex<CommitState>,
}

#[derive(Debug, Default)]
struct CommitState {
    epochs: HashMap<String, u64>,
    in_flight: HashMap<String, InFlight>,
}

#[derive(Debug, Default)]
struct InFlight {
    next_serial: u64,
    slots: HashMap<u64, Slot>,
}

#[derive(Debug)]
struct Slot {
    started: bool,
    waiters: Vec<oneshot::Sender<()>>,
}

/// 一次提交任务的凭据；drop 即结算。
#[derive(Debug)]
pub(super) struct CommitTicket {
    commits: Arc<Commits>,
    logical_env_id: String,
    serial: u64,
    epoch: u64,
}

impl Commits {
    /// 当前代际；从未 close 过的环境为 0。
    pub(super) fn epoch(&self, logical_env_id: &str) -> u64 {
        lock(&self.state)
            .epochs
            .get(logical_env_id)
            .copied()
            .unwrap_or(0)
    }

    /// 登记一次在途提交并返回凭据。
    ///
    /// 必须在持有该环境 start gate 时调用：close 同持该 gate，因此登记与 close
    /// 的代际递增不会交错。
    pub(super) fn begin(self: &Arc<Self>, logical_env_id: &str) -> CommitTicket {
        let mut state = lock(&self.state);
        let epoch = state.epochs.get(logical_env_id).copied().unwrap_or(0);
        let in_flight = state
            .in_flight
            .entry(logical_env_id.to_owned())
            .or_default();
        let serial = in_flight.next_serial;
        in_flight.next_serial += 1;
        in_flight.slots.insert(
            serial,
            Slot {
                started: false,
                waiters: Vec::new(),
            },
        );
        CommitTicket {
            commits: Arc::clone(self),
            logical_env_id: logical_env_id.to_owned(),
            serial,
            epoch,
        }
    }

    /// 递增代际（tombstone）；close 在提交锁内调用。
    pub(super) fn advance(&self, logical_env_id: &str) {
        let mut state = lock(&self.state);
        let epoch = state.epochs.entry(logical_env_id.to_owned()).or_insert(0);
        *epoch = epoch.wrapping_add(1);
    }

    /// 等待所有**已开始执行**的提交任务结算。
    ///
    /// 未开始的任务不会推进（可能所属 runtime 未被调度），但它们同样不会产生任何
    /// 写入：拿到提交锁后看到新代际即放弃。这里只等已经进入任务体的那部分，
    /// 因此不会无限等待一个未被调度的 future。
    pub(super) async fn settle_started(&self, logical_env_id: &str) {
        loop {
            let waiters = {
                let mut state = lock(&self.state);
                let Some(in_flight) = state.in_flight.get_mut(logical_env_id) else {
                    return;
                };
                let mut receivers = Vec::new();
                for slot in in_flight.slots.values_mut() {
                    if !slot.started {
                        continue;
                    }
                    let (sender, receiver) = oneshot::channel();
                    slot.waiters.push(sender);
                    receivers.push(receiver);
                }
                receivers
            };
            if waiters.is_empty() {
                return;
            }
            for receiver in waiters {
                let _ = receiver.await;
            }
        }
    }
}

impl CommitTicket {
    /// 登记时的代际是否仍是当前代际；必须在持提交锁时判定。
    pub(super) fn is_current(&self) -> bool {
        self.commits.epoch(&self.logical_env_id) == self.epoch
    }

    /// 标记任务体已开始执行；由 owned 任务的第一行调用。
    pub(super) fn mark_started(&self) {
        let mut state = lock(&self.commits.state);
        if let Some(slot) = state
            .in_flight
            .get_mut(&self.logical_env_id)
            .and_then(|in_flight| in_flight.slots.get_mut(&self.serial))
        {
            slot.started = true;
        }
    }
}

impl Drop for CommitTicket {
    fn drop(&mut self) {
        let waiters = {
            let mut state = lock(&self.commits.state);
            let Some(in_flight) = state.in_flight.get_mut(&self.logical_env_id) else {
                return;
            };
            let slot = in_flight.slots.remove(&self.serial);
            if in_flight.slots.is_empty() {
                state.in_flight.remove(&self.logical_env_id);
            }
            slot.map(|slot| slot.waiters).unwrap_or_default()
        };
        for waiter in waiters {
            let _ = waiter.send(());
        }
    }
}

impl Manager {
    /// 在 owned 任务里执行一次身份提交：代际校验 + 写盘 + 内存提交都在提交锁内。
    ///
    /// `commit` 在提交锁内运行；`Ok(None)` 表示任务拿到锁时该环境已被 close 递增
    /// 代际，写入被丢弃。任务在 spawn **之前**登记（仍持 start gate），因此请求
    /// future 被取消不会丢失这次提交，close 也能观察到它。
    pub(super) async fn run_commit<T, F>(
        &self,
        logical_env_id: &str,
        commit: F,
    ) -> Result<Option<T>, SwarmError>
    where
        T: Send + 'static,
        F: FnOnce(Manager) -> CommitFuture<T> + Send + 'static,
    {
        let ticket = self.inner.commits.begin(logical_env_id);
        let manager = self.clone();
        let id = logical_env_id.to_owned();
        let task = tokio::spawn(async move {
            ticket.mark_started();
            let _guard = manager.commit_lock(&id).lock_owned().await;
            if !ticket.is_current() {
                return Ok(None);
            }
            let value = commit(manager).await?;
            Ok(Some(value))
        });
        task.await.map_err(|error| {
            SwarmError::new(
                ErrorCode::InternalError,
                format!("sandbox commit task failed: {error}"),
            )
        })?
    }
}
