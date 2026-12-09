//! 传输无关的事件拼接状态机。
//!
//! 回放 backlog、跟随广播、按持久 `item.seq` 去重、心跳与终止 `gap` 只在这里
//! 实现一次：公共 SSE（[`crate::http::sse`]）与 actor→gateway 内层流
//! （[`crate::actor::swarm`]）都消费 [`ActiveSubscription::next_frame`]，各自只做
//! 帧编码。
//!
//! 规则（设计 §2.4.5）：
//!
//! 1. 只有持久 `item.seq` 推进游标；`Delta`/`Turn`/`Official`/`Raw` 不推进。
//! 2. backlog 与 live 重叠时按 seq 去重，显式 cursor 不被尾部读取覆盖。
//! 3. 广播滞后（`Lagged`）合成一帧 `gap(lag)` 后结束，只影响该 receiver。
//! 4. 从 live 收到 `gap` 时原样输出并结束：gap 是终止帧。
//! 5. 代次结束（删除/休眠/宿主离开）带有原因时补一帧 `gap(reason)` 再 EOF；
//!    没有原因（进程关闭）是正常 EOF。
//! 6. 心跳只报告 `tail`，不推进游标，也不是事件。

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::broadcast;
use tokio::time::{interval, Interval, MissedTickBehavior};

use crate::domain::{GapReason, StreamEvent};
use crate::service::{EventSubscription, SubscriptionStream};

/// 拼接后交给传输层编码的一帧。
///
/// `StreamEvent` 本身就是最大的变体（官方快照）；和它一样不装箱：每帧一次
/// 堆分配只换来一个枚举大小的数字。
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum StreamFrame {
    Event(StreamEvent),
    Heartbeat {
        last_item_seq: u64,
    },
    Gap {
        from_seq: u64,
        to_seq: u64,
        reason: GapReason,
    },
}

/// 一次订阅的活动状态：先回放，再跟随 live，直到 `gap` 或 EOF。
#[derive(Debug)]
pub(crate) struct ActiveSubscription {
    backlog: VecDeque<StreamEvent>,
    live: SubscriptionStream,
    tail: Arc<std::sync::atomic::AtomicU64>,
    /// `None` 用于 actor→gateway 内层流：公共层单独生成心跳。
    heartbeat: Option<Interval>,
    /// 已交付的持久位置（dedupe 与 gap 区间）。
    last_seq: u64,
    ended: bool,
}

/// `next_frame` 的唤醒源；把借用收敛在 `wait` 内，后续处理才能独占状态。
#[allow(clippy::large_enum_variant)]
enum Wake {
    Live(Result<StreamEvent, broadcast::error::RecvError>),
    Heartbeat,
}

impl ActiveSubscription {
    /// 公共 SSE：按 `heartbeat` 周期报告会话尾。
    pub(crate) fn new(subscription: EventSubscription, heartbeat: Duration) -> Self {
        let mut heartbeat = interval(heartbeat.max(Duration::from_millis(1)));
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // First tick is immediate by default; delay it so a fresh stream does
        // not open with a heartbeat before its backlog.
        heartbeat.reset();
        Self::assemble(subscription, Some(heartbeat))
    }

    /// actor→gateway 内层流：不产生心跳帧。
    #[cfg(any(feature = "rivet", test))]
    pub(crate) fn without_heartbeat(subscription: EventSubscription) -> Self {
        Self::assemble(subscription, None)
    }

    fn assemble(subscription: EventSubscription, heartbeat: Option<Interval>) -> Self {
        let last_seq = subscription.start();
        let tail = subscription.tail();
        let (backlog, live) = subscription.into_parts();
        Self {
            backlog: backlog.into(),
            live,
            tail,
            heartbeat,
            last_seq,
            ended: false,
        }
    }

    /// 已交付的持久位置；新订阅从调用方固定的 cursor 起步。
    #[cfg(test)]
    pub(crate) fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// 下一帧；`None` 表示流结束（gap 之后或正常 EOF）。
    pub(crate) async fn next_frame(&mut self) -> Option<StreamFrame> {
        loop {
            if self.ended {
                return None;
            }
            while let Some(event) = self.backlog.pop_front() {
                if let Some(frame) = self.accept(event) {
                    return Some(frame);
                }
            }
            match self.wait().await {
                Wake::Heartbeat => {
                    return Some(StreamFrame::Heartbeat {
                        last_item_seq: self.tail.load(Ordering::Relaxed),
                    });
                }
                Wake::Live(Ok(event)) => {
                    if let Some(frame) = self.accept(event) {
                        return Some(frame);
                    }
                }
                Wake::Live(Err(broadcast::error::RecvError::Lagged(skipped))) => {
                    // 丢帧可能包含 turn 终态：报一次 gap 后结束，让客户端按最后
                    // 一个持久 seq 重连，而不是静默继续。
                    self.ended = true;
                    return Some(StreamFrame::Gap {
                        from_seq: self.last_seq.saturating_add(1),
                        to_seq: self.last_seq.saturating_add(skipped),
                        reason: GapReason::Lag,
                    });
                }
                Wake::Live(Err(broadcast::error::RecvError::Closed)) => {
                    self.ended = true;
                    return self.end_frame();
                }
            }
        }
    }

    /// 等待 live 事件或心跳。字段级借用在此结束，调用方才能继续改状态。
    async fn wait(&mut self) -> Wake {
        let Self {
            live, heartbeat, ..
        } = self;
        match heartbeat {
            Some(interval) => tokio::select! {
                biased;
                received = live.recv() => Wake::Live(received),
                _ = interval.tick() => Wake::Heartbeat,
            },
            None => Wake::Live(live.recv().await),
        }
    }

    fn accept(&mut self, event: StreamEvent) -> Option<StreamFrame> {
        match event {
            StreamEvent::Item(item) => {
                // backlog 与 live 可以重叠；seq 是唯一去重键。
                if item.seq <= self.last_seq {
                    return None;
                }
                self.last_seq = item.seq;
                Some(StreamFrame::Event(StreamEvent::Item(item)))
            }
            StreamEvent::Gap {
                from_seq,
                to_seq,
                reason,
            } => {
                // gap 是终止帧：之后不再有可信事件。
                self.ended = true;
                Some(StreamFrame::Gap {
                    from_seq,
                    to_seq,
                    reason,
                })
            }
            other => Some(StreamFrame::Event(other)),
        }
    }

    /// 代次结束时补发的终止帧：有原因必须让客户端看到，无原因是正常 EOF。
    fn end_frame(&self) -> Option<StreamFrame> {
        let reason = self.live.end_reason()?;
        Some(StreamFrame::Gap {
            from_seq: self.last_seq.saturating_add(1),
            // 上界是当前会话尾；空区间表示“没有已证明丢失的持久行，只是流结束”。
            to_seq: self.tail.load(Ordering::Relaxed).max(self.last_seq),
            reason,
        })
    }
}

#[cfg(test)]
#[path = "stream_test.rs"]
mod tests;
