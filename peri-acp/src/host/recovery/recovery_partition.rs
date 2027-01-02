//! 恢复范围的纯分区：根、子候选与「某 thread 的直接 working 子任务」。
//!
//! 这里不读存储、不建收件地址：把「哪些 thread 是候选、哪些是某个 thread 的直接子」
//! 从协调器里分出来，使边界判定可以单独断言。

use peri_acp_types::recovery::{RecoveryCandidate, RecoveryScope};
use peri_acp_types::thread::ThreadId;
use std::collections::{HashMap, HashSet};

/// 一次进入的范围分区（候选均已在存储侧过滤为 `working`）。
pub(super) struct RecoveryPartition {
    pub(super) root_thread_id: ThreadId,
    /// 根自身仍为 `working` 时的候选；否则根不启动模型。
    pub(super) root: Option<RecoveryCandidate>,
    /// 根之外的候选，保持存储返回的创建时间顺序。
    pub(super) children: Vec<RecoveryCandidate>,
}

impl RecoveryPartition {
    /// 每个 working 候选至多有一个结果收件人。去掉没有下属的候选并逐层
    /// 扣除它们的回报，剩下的恰好是互相等待或向自己回报的线程。
    pub(super) fn cyclic_recipients(&self) -> HashSet<&ThreadId> {
        let routes: HashMap<_, _> = self
            .children
            .iter()
            .filter_map(|child| Some((&child.thread_id, child.parent_thread_id.as_ref()?)))
            .collect();
        let mut waiting: HashMap<_, _> = routes.keys().map(|&id| (id, 0usize)).collect();
        for &target in routes.values() {
            if let Some(count) = waiting.get_mut(target) {
                *count += 1;
            }
        }
        let mut ready: Vec<_> = waiting
            .iter()
            .filter_map(|(&id, &count)| (count == 0).then_some(id))
            .collect();
        while let Some(id) = ready.pop() {
            let target = routes[id];
            if let Some(count) = waiting.get_mut(target) {
                *count -= 1;
                if *count == 0 {
                    ready.push(target);
                }
            }
        }
        waiting
            .into_iter()
            .filter_map(|(id, count)| (count > 0).then_some(id))
            .collect()
    }

    /// `thread_id` 的直接 `working` 子候选：提醒的任务列表只写这些。
    pub(super) fn direct_children_of(&self, thread_id: &ThreadId) -> Vec<ThreadId> {
        self.children
            .iter()
            .filter(|candidate| candidate.parent_thread_id.as_ref() == Some(thread_id))
            .map(|candidate| candidate.thread_id.clone())
            .collect()
    }
}

/// 按根切分范围：根候选与其余候选分开，顺序不变。
pub(super) fn partition(scope: RecoveryScope) -> RecoveryPartition {
    let mut root = None;
    let mut children = Vec::new();
    for candidate in scope.candidates {
        if candidate.thread_id == scope.root_thread_id {
            root = Some(candidate);
        } else {
            children.push(candidate);
        }
    }
    RecoveryPartition {
        root_thread_id: scope.root_thread_id,
        root,
        children,
    }
}

#[cfg(test)]
#[path = "scope_test.rs"]
mod tests;
