//! 任务消费者共享的并发任务集与原语。
//!
//! 两个消费者共享同一任务集骨架：`JoinSet` 承载执行、`Running` 记录任务键与元数据、
//! 每个任务获得根令牌的子令牌、稳定 claimId 与有界 drain。并发上限、冲突/租约策略、
//! 完成后的登记保留和任务分派仍由各自 adapter 决定。

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::time::Duration;

use tokio::task::{Id, JoinError, JoinSet};
use tokio_util::sync::CancellationToken;

/// 运行中任务集合：JoinSet 执行 + 按逻辑键登记的 Running 状态。
pub(crate) struct Scheduler<K, M> {
    root: CancellationToken,
    limit: Option<usize>,
    jobs: JoinSet<Result<(), String>>,
    running: HashMap<Id, Running<K, M>>,
    by_key: HashMap<K, Id>,
    claims: HashMap<K, String>,
}

struct Running<K, M> {
    key: K,
    meta: M,
    cancel: CancellationToken,
}

/// 一个 JoinSet 任务完成后的离开事件；`key` 在任务被提前移出登记时为 `None`。
pub(crate) struct Departure<K> {
    pub key: Option<K>,
    pub outcome: Result<Result<(), String>, JoinError>,
}

pub(crate) struct DrainOutcome {
    pub drained: bool,
    pub remaining: usize,
}

impl<K, M> Scheduler<K, M>
where
    K: Clone + Eq + Hash,
{
    pub(crate) fn new(root: CancellationToken, limit: Option<usize>) -> Self {
        Self {
            root,
            limit,
            jobs: JoinSet::new(),
            running: HashMap::new(),
            by_key: HashMap::new(),
            claims: HashMap::new(),
        }
    }

    /// 仍可接受新任务（未达本地上限）。
    pub(crate) fn can_spawn(&self) -> bool {
        self.limit.is_none_or(|limit| self.running.len() < limit)
    }

    /// JoinSet 中是否还有待回收任务。
    pub(crate) fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub(crate) fn is_running(&self, key: &K) -> bool {
        self.by_key.contains_key(key)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&K, &M, &CancellationToken)> {
        self.running
            .values()
            .map(|entry| (&entry.key, &entry.meta, &entry.cancel))
    }

    /// 为任务创建根令牌的子令牌并加入 JoinSet；重复键或超限时拒绝。
    pub(crate) fn spawn<F, Fut>(&mut self, key: K, meta: M, job: F) -> bool
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        if !self.can_spawn() || self.by_key.contains_key(&key) {
            return false;
        }
        let cancel = self.root.child_token();
        let handle = self.jobs.spawn(job(cancel.clone()));
        self.by_key.insert(key.clone(), handle.id());
        self.running
            .insert(handle.id(), Running { key, meta, cancel });
        true
    }

    /// 等待一个任务结束并返回其逻辑键；登记保留到 adapter 显式移除或 retain。
    pub(crate) async fn join_next(&mut self) -> Option<Departure<K>> {
        let joined = self.jobs.join_next_with_id().await?;
        let (id, outcome) = match joined {
            Ok((id, outcome)) => (id, Ok(outcome)),
            Err(error) => (error.id(), Err(error)),
        };
        let key = self.running.get(&id).map(|entry| entry.key.clone());
        Some(Departure { key, outcome })
    }

    /// 移除登记；完成后的 JoinSet 结果仍可经 join_next 回收。
    pub(crate) fn remove(&mut self, key: &K) -> bool {
        let Some(id) = self.by_key.remove(key) else {
            return false;
        };
        self.running.remove(&id);
        true
    }

    /// 取消满足条件的子令牌，保留 Running 登记。
    pub(crate) fn cancel_where(&mut self, mut predicate: impl FnMut(&K, &M) -> bool) -> usize {
        let mut cancelled = 0;
        for entry in self.running.values() {
            if predicate(&entry.key, &entry.meta) {
                entry.cancel.cancel();
                cancelled += 1;
            }
        }
        cancelled
    }

    /// 保留满足条件的 Running 登记；其余取消并移出登记。
    pub(crate) fn retain_running(&mut self, mut keep: impl FnMut(&K) -> bool) {
        let stale: Vec<K> = self
            .running
            .values()
            .filter(|entry| !keep(&entry.key))
            .map(|entry| entry.key.clone())
            .collect();
        for key in stale {
            if let Some(id) = self.by_key.remove(&key) {
                if let Some(entry) = self.running.remove(&id) {
                    entry.cancel.cancel();
                }
            }
        }
    }

    /// 稳定 claimId：同一逻辑键在显式遗忘前复用同一标识。
    pub(crate) fn claim_id(&mut self, key: &K) -> String {
        self.claims
            .entry(key.clone())
            .or_insert_with(|| uuid::Uuid::new_v4().to_string())
            .clone()
    }

    pub(crate) fn forget_claim(&mut self, key: &K) -> Option<String> {
        self.claims.remove(key)
    }

    pub(crate) fn retain_claims(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.claims.retain(|key, _| keep(key));
    }

    async fn join_and_remove(&mut self) -> Option<Departure<K>> {
        let departure = self.join_next().await?;
        if let Some(key) = departure.key.clone() {
            self.remove(&key);
        }
        Some(departure)
    }

    /// 有界收口：等待所有任务结束；超时则强制中止并回收全部任务。
    pub(crate) async fn drain<F>(&mut self, timeout: Duration, mut on_departure: F) -> DrainOutcome
    where
        F: FnMut(Departure<K>),
    {
        let within = tokio::time::timeout(timeout, async {
            while let Some(departure) = self.join_and_remove().await {
                on_departure(departure);
            }
        })
        .await;
        if within.is_ok() {
            return DrainOutcome {
                drained: true,
                remaining: 0,
            };
        }
        let remaining = self.jobs.len();
        self.jobs.abort_all();
        while let Some(departure) = self.join_and_remove().await {
            on_departure(departure);
        }
        DrainOutcome {
            drained: false,
            remaining,
        }
    }
}

/// 等待 `work`；取消触发时返回 `None` 并丢弃未完成的 future（ctx.cancel 保持 None）。
pub(crate) async fn select_cancel<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::pin!(work);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        output = &mut work => Some(output),
    }
}

#[cfg(test)]
#[path = "jobs_test.rs"]
mod tests;
