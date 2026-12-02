//! idle 扫描定时器：周期由阈值推导，扫描本身在 [`Manager::sweep_idle`]。
//!
//! Bun `idleSweepIntervalMs`：`clamp(floor(idleMs / 4), 250, 30_000)`；`idle_ms=0`
//! 关闭回收。定时器串行执行扫描（上一轮结束才等待下一轮），停止时排在当前扫描之后。

use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::lifecycle::Manager;

/// 扫描周期；`0` 关闭时返回 `None`。
#[must_use]
pub fn sweep_interval(idle_ms: u64) -> Option<Duration> {
    if idle_ms == 0 {
        return None;
    }
    let quarter = idle_ms / 4;
    Some(Duration::from_millis(quarter.clamp(250, 30_000)))
}

/// 后台扫描任务句柄。
pub struct Sweeper {
    shutdown: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

impl Sweeper {
    /// 启动周期扫描；`idle_ms=0` 时不创建任务。
    pub fn spawn(manager: Manager, idle_ms: u64) -> Option<Self> {
        let period = sweep_interval(idle_ms)?;
        let (shutdown, mut receiver) = watch::channel(false);
        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(period) => {
                        let result = manager.sweep_idle().await;
                        if !result.reclaimed.is_empty() || !result.in_flight.is_empty() {
                            tracing::info!(
                                event = "swarm_idle_sweep",
                                idle_ms,
                                reclaimed = ?result.reclaimed,
                                in_flight = ?result.in_flight,
                                "idle sweep"
                            );
                        }
                    }
                    changed = receiver.changed() => {
                        if changed.is_err() || *receiver.borrow() {
                            break;
                        }
                    }
                }
            }
        });
        Some(Self { shutdown, handle })
    }

    /// 请求停止并等待当前扫描结束。
    pub async fn stop(self) {
        let _ = self.shutdown.send(true);
        let _ = self.handle.await;
    }
}

#[cfg(test)]
#[path = "idle_test.rs"]
mod tests;
