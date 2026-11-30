//! 推送流的通知路由：(server, subscriptionId) → 对应流的接收端。
//!
//! `notifications/events/*` 的每条消息都在 `params._meta["io.modelcontextprotocol/subscriptionId"]`
//! 携带父 `events/stream` 请求 id（stdio 上多条流共享 stdout）。rmcp 不会为
//! `events/stream` 注册 subscription channel，因此这些通知一定落到
//! `ClientHandler::on_custom_notification`，由本路由按 id 分发。
//!
//! **注册前竞态**：`notifications/events/active` 可能在流任务拿到句柄 id、完成
//! `register` 之前到达（handler 回调与流任务不在同一 task 上）。路由为每个 server
//! 保留一个小上限的待收养队列，`register` 时按 id 收养，避免丢掉 `active`
//! （它带授予的 `heartbeatMs`，丢了会被误判成死流）。

use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use rmcp::model::RequestId;
use serde_json::Value;
use tokio::sync::mpsc;

use super::protocol::{is_events_notification, parse_stream_frame, StreamFrame};

/// 单条流的通知缓冲上限（正常一条流每秒至多数条）。
pub(crate) const STREAM_CHANNEL_CAPACITY: usize = 64;
/// 每个 server 在注册前最多缓存的通知条数。
const MAX_PENDING_FRAMES: usize = 32;

/// 注册前到达的一帧：保留关联键以便精确收养。
struct PendingFrame {
    subscription_id: Option<RequestId>,
    frame: StreamFrame,
}

/// 一条已注册流的发送端与「有通知被丢弃」标记。
#[derive(Clone)]
struct StreamSlot {
    sender: mpsc::Sender<StreamFrame>,
    overflowed: Arc<AtomicBool>,
}

#[derive(Default)]
struct RouterState {
    streams: HashMap<String, HashMap<RequestId, StreamSlot>>,
    pending: HashMap<String, VecDeque<PendingFrame>>,
}

/// 一条流的路由句柄：接收端 + 缓冲溢出标记。
///
/// 缓冲满时通知会被丢弃，而后续 accepted 帧仍会推进 cursor；流任务必须通过
/// [`Self::take_overflow`] 观察并报告缺口，不能只留 debug 日志。
pub(crate) struct StreamRoute {
    pub(crate) frames: mpsc::Receiver<StreamFrame>,
    overflowed: Arc<AtomicBool>,
}

impl StreamRoute {
    /// 自上次检查以来是否有通知因缓冲满被丢弃（读取即清零）。
    pub(crate) fn take_overflow(&self) -> bool {
        self.overflowed.swap(false, Ordering::AcqRel)
    }
}

/// 进程内 events 通知路由（部署级，一个 pool 一份）。
#[derive(Default)]
pub(crate) struct EventNotificationRouter {
    state: Mutex<RouterState>,
}

impl EventNotificationRouter {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 为一条新建的 `events/stream` 请求注册接收端，并收养注册前已到达的帧。
    pub(crate) fn register(&self, server: &str, id: &RequestId) -> StreamRoute {
        let (sender, frames) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let overflowed = Arc::new(AtomicBool::new(false));
        let mut state = self.state.lock();
        state.streams.entry(server.to_string()).or_default().insert(
            id.clone(),
            StreamSlot {
                sender,
                overflowed: Arc::clone(&overflowed),
            },
        );
        let adopted = take_matching(&mut state, server, id);
        if adopted > 0 {
            tracing::debug!(server, adopted, "MCP events 流已收养注册前到达的通知");
        }
        drop(state);
        StreamRoute { frames, overflowed }
    }

    /// 注销并丢弃该流的待投递帧（流结束 / 取消后调用）。
    pub(crate) fn unregister(&self, server: &str, id: &RequestId) {
        let mut state = self.state.lock();
        if let Some(streams) = state.streams.get_mut(server) {
            streams.remove(id);
            if streams.is_empty() {
                state.streams.remove(server);
            }
        }
    }

    /// 路由一条通知。
    ///
    /// 返回 `true` 表示「这条通知属于 events 面，已消费或已缓冲」——调用方不得再
    /// 交给 [`crate::mcp::client::NotificationTap`]（否则会给 `active` / `heartbeat`
    /// 生成无意义的诊断噪音）。非 events 方法返回 `false`，既有通知路径逐位不变。
    pub(crate) fn route(
        &self,
        server: &str,
        method: &str,
        params: Option<&Value>,
        subscription_id: Option<&RequestId>,
    ) -> bool {
        if !is_events_notification(method) {
            return false;
        }
        let Some(frame) = parse_stream_frame(method, params) else {
            return false;
        };
        let mut state = self.state.lock();
        if let Some(slot) = subscription_id.and_then(|id| {
            state
                .streams
                .get(server)
                .and_then(|streams| streams.get(id))
        }) {
            match slot.sender.try_send(frame) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    // 通知已丢：标记溢出，让流任务经既有诊断路径报告 gap
                    // （后续 accepted 帧仍会推进 cursor，重连不会重放）。
                    slot.overflowed.store(true, Ordering::Release);
                    tracing::warn!(
                        server,
                        method,
                        "MCP events 流缓冲已满，丢弃该通知并标记缺口"
                    );
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    tracing::debug!(server, method, "MCP events 流接收端已关闭，丢弃该通知");
                }
            }
            return true;
        }
        match frame {
            // `list_changed` 没有订阅 id，v1 不订阅，只记 debug。
            StreamFrame::ListChanged => {
                tracing::debug!(server, "MCP events 类型通知（v1 不订阅 eventsListChanged）");
                true
            }
            frame => {
                let subscription_id = subscription_id.cloned();
                push_pending(
                    &mut state,
                    server,
                    PendingFrame {
                        subscription_id,
                        frame,
                    },
                );
                true
            }
        }
    }

    /// 清空某个 server 的全部路由与待收养帧（连接停止 / 关闭路径）。
    ///
    /// 返回该 server 是否仍有推送流：有 ⇒ 停止路径应给流任务一个写出
    /// `notifications/cancelled` 的有界窗口，再 abort 剩余任务。
    pub(crate) fn clear_server(&self, server: &str) -> bool {
        let mut state = self.state.lock();
        let had_streams = state.streams.remove(server).is_some();
        state.pending.remove(server);
        had_streams
    }
}

/// 连接级 events 通知入口：把 `(server, method, params, subscriptionId)` 绑定成
/// 一次调用，让 `ClientHandler` 只持有一个可选字段就能分流。
pub(crate) struct EventNotificationSink {
    router: Arc<EventNotificationRouter>,
    server: String,
}

impl EventNotificationSink {
    pub(crate) fn new(router: Arc<EventNotificationRouter>, server: impl Into<String>) -> Self {
        Self {
            router,
            server: server.into(),
        }
    }

    /// 见 [`EventNotificationRouter::route`]。
    pub(crate) fn route(
        &self,
        method: &str,
        params: Option<&Value>,
        subscription_id: Option<RequestId>,
    ) -> bool {
        self.router
            .route(&self.server, method, params, subscription_id.as_ref())
    }
}

fn push_pending(state: &mut RouterState, server: &str, pending: PendingFrame) {
    let queue = state.pending.entry(server.to_string()).or_default();
    if queue.len() >= MAX_PENDING_FRAMES {
        queue.pop_front();
        tracing::debug!(server, "MCP events 注册前缓冲已满，丢弃最旧通知");
    }
    queue.push_back(pending);
}

/// 收养与 `id` 匹配的待处理帧（其余保留给各自的流）。
fn take_matching(state: &mut RouterState, server: &str, id: &RequestId) -> usize {
    let Some(slot) = state
        .streams
        .get(server)
        .and_then(|streams| streams.get(id))
        .cloned()
    else {
        return 0;
    };
    let Some(queue) = state.pending.get_mut(server) else {
        return 0;
    };
    let mut adopted = 0;
    let mut retained = VecDeque::with_capacity(queue.len());
    while let Some(pending) = queue.pop_front() {
        if pending.subscription_id.as_ref() == Some(id) {
            if slot.sender.try_send(pending.frame).is_ok() {
                adopted += 1;
            } else {
                slot.overflowed.store(true, Ordering::Release);
            }
        } else {
            retained.push_back(pending);
        }
    }
    let drained = retained.is_empty();
    *queue = retained;
    if drained {
        state.pending.remove(server);
    }
    adopted
}
