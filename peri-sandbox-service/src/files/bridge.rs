//! 写入准入与每目标串行，逐条对齐 Bun `swarm/files.ts`。
//!
//! 两层闸门各自独立：
//!
//! - **全局准入**：最多 [`MAX_PENDING_WRITE_REQUESTS`] 个写请求（活动 + 等待）与
//!   [`MAX_PENDING_WRITE_BYTES`] 声明字节。声明缺失或非法时按请求体上限计费，
//!   绝不低估；请求在 body 读取前取 lease，提交完成才释放。满 → 503
//!   `write_queue_full`。
//! - **每目标串行**：key 是 `sandboxId\0<logical path>`，同一目标最多
//!   [`MAX_PENDING_WRITES_PER_TARGET`] 个写（含当前持有者）。`rename` 本身让并发
//!   写"最后一次提交获胜"，但提交后的复核不能让先提交者看到后提交者的文件再把它
//!   删掉；FIFO 链让每个写（含回滚）看到已结算的目标，并限住单个热点路径。
//!
//! 生产进程只有一个 [`crate::admin::AdminState`]，所以 bridge 即进程级闸门；
//! 测试为每个 harness 建一个，避免共享全局状态。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::errors::{ErrorCode, SwarmError};

use super::MAX_FILE_REQUEST_BYTES;

/// 同时准入的写请求数（活动 + 等待）。
pub(crate) const MAX_PENDING_WRITE_REQUESTS: usize = 64;
/// 准入的声明字节上限（活动 + 等待）。
pub(crate) const MAX_PENDING_WRITE_BYTES: u64 = 64 * 1024 * 1024;
/// 一个逻辑目标最多持有的写数（当前持有者 + 等待者）。
pub(crate) const MAX_PENDING_WRITES_PER_TARGET: usize = 8;

const QUEUE_FULL: &str = "too many workspace writes are pending; retry later.";
const TARGET_FULL: &str = "too many writes are pending for this path; retry later.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 进程内写闸门：全局准入计数 + 每目标 FIFO 队列。
#[derive(Default)]
pub(crate) struct FileBridge {
    admission: Mutex<AdmissionState>,
    targets: Mutex<HashMap<String, TargetQueue>>,
}

#[derive(Default)]
struct AdmissionState {
    requests: usize,
    bytes: u64,
}

struct TargetQueue {
    /// 持有或等待该目标的写数。
    pending: usize,
    /// 每目标 FIFO；`tokio::sync::Mutex` 的等待队列是公平的。
    gate: Arc<tokio::sync::Mutex<()>>,
}

/// 一次写请求的准入 lease；`release` 幂等，drop 时自动结算。
pub(crate) struct WriteAdmission {
    bridge: Arc<FileBridge>,
    billed: u64,
    released: AtomicBool,
}

impl WriteAdmission {
    /// 归还请求槽与声明字节；重复调用无副作用。
    pub(crate) fn release(&self) {
        if self.released.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut state = lock(&self.bridge.admission);
        state.requests = state.requests.saturating_sub(1);
        state.bytes = state.bytes.saturating_sub(self.billed);
    }
}

impl Drop for WriteAdmission {
    fn drop(&mut self) {
        self.release();
    }
}

/// 一个已获得的目标位置；drop 时出队并唤醒下一个等待者。
pub(crate) struct TargetGuard {
    bridge: Arc<FileBridge>,
    key: String,
    gate: Arc<tokio::sync::Mutex<()>>,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

impl Drop for TargetGuard {
    fn drop(&mut self) {
        let mut targets = lock(&self.bridge.targets);
        let Some(entry) = targets.get_mut(&self.key) else {
            return;
        };
        entry.pending = entry.pending.saturating_sub(1);
        // 身份比较，不只比 key：队列排空后新建的同名队列不能被已结束的写删掉。
        if entry.pending == 0 && Arc::ptr_eq(&entry.gate, &self.gate) {
            targets.remove(&self.key);
        }
    }
}

impl FileBridge {
    /// 在读取 body 之前占用一个写请求槽。
    ///
    /// 声明值缺失或非法时按 [`MAX_FILE_REQUEST_BYTES`] 计费，与 Bun
    /// `billedBytes` 一致：未知大小绝不被低估。
    pub(crate) fn admit(
        self: &Arc<Self>,
        declared: Option<u64>,
    ) -> Result<WriteAdmission, SwarmError> {
        let billed = declared.unwrap_or(MAX_FILE_REQUEST_BYTES as u64);
        let mut state = lock(&self.admission);
        if state.requests >= MAX_PENDING_WRITE_REQUESTS
            || state.bytes.saturating_add(billed) > MAX_PENDING_WRITE_BYTES
        {
            return Err(SwarmError::new(ErrorCode::WriteQueueFull, QUEUE_FULL));
        }
        state.requests += 1;
        state.bytes += billed;
        Ok(WriteAdmission {
            bridge: Arc::clone(self),
            billed,
            released: AtomicBool::new(false),
        })
    }

    /// 等同一逻辑目标上的所有先前写结束，返回一个位置 guard。
    ///
    /// 名额检查与入队在同一个锁内完成，突发的 POST 不会看到过期计数。
    pub(crate) async fn lock_target(
        self: &Arc<Self>,
        key: &str,
    ) -> Result<TargetGuard, SwarmError> {
        let gate = {
            let mut targets = lock(&self.targets);
            let entry = targets
                .entry(key.to_owned())
                .or_insert_with(|| TargetQueue {
                    pending: 0,
                    gate: Arc::new(tokio::sync::Mutex::new(())),
                });
            if entry.pending >= MAX_PENDING_WRITES_PER_TARGET {
                return Err(SwarmError::new(ErrorCode::WriteQueueFull, TARGET_FULL));
            }
            entry.pending += 1;
            Arc::clone(&entry.gate)
        };
        let guard = Arc::clone(&gate).lock_owned().await;
        Ok(TargetGuard {
            bridge: Arc::clone(self),
            key: key.to_owned(),
            gate,
            _guard: guard,
        })
    }

    /// 当前目标的在队写数（活动 + 等待）；仅供测试断言。
    #[cfg(test)]
    pub(crate) fn target_pending(&self, key: &str) -> usize {
        lock(&self.targets)
            .get(key)
            .map(|entry| entry.pending)
            .unwrap_or(0)
    }

    /// 当前准入的请求数；仅供测试断言。
    #[cfg(test)]
    pub(crate) fn pending_requests(&self) -> usize {
        lock(&self.admission).requests
    }
}

#[cfg(test)]
#[path = "bridge_test.rs"]
mod tests;
