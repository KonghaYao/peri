//! 每会话 SSE 订阅：通道代次、预算、可失败注册与回放。
//!
//! 订阅注册必须**先**创建接收端、固定起点并检查预算，**再**读取持久
//! backlog：反过来会让并发追加落在回放与实时之间。注册是可失败的——预算
//! 超限与 key 不匹配都在返回订阅前报错，调用方（HTTP create、actor
//! `/events`、gateway）据此返回 503/404，而不是交出一个立刻关闭的空流。
//!
//! 预订阅（`RegisterMode::PreSubscribe`）不读行、不激活：`create_session`
//! 之前就要有接收端，否则首轮的早期事件会丢失。带游标的订阅
//! （`RegisterMode::Existing`）先激活并校验会话行，再按游标回放。

use std::sync::atomic::Ordering;

use super::*;
use crate::domain::GapReason;
use crate::service::{EventSubscription, SubscriptionStream};

/// 一次注册的会话前提。
#[derive(Clone, Copy, Debug)]
pub(super) enum RegisterMode {
    /// 建会话前预订阅：不读行、不激活；起点固定为 tail。
    PreSubscribe,
    /// 已有会话：激活 + `require_row`；起点由调用方固定。
    Existing,
}

/// 一个会话代次的 SSE 通道。
///
/// 通道在宿主装配时创建；删除、休眠与宿主替换调用
/// [`AcpSwarmService::end_hub`] 先广播终止原因再丢弃 sender，因此即使正在拆除的
/// runtime 仍持有 sender 克隆，订阅也会立即收到 `gap` 后 EOF（S3）。休眠/进程
/// 关闭时 hub 随执行者一起丢弃，watch sender 的 drop 结束订阅（无原因即正常
/// EOF）。
#[derive(Clone, Debug)]
pub(super) struct StreamHub {
    logical_id: String,
    sender: broadcast::Sender<StreamEvent>,
    tail: Arc<AtomicU64>,
    end: watch::Sender<Option<GapReason>>,
    /// Process-level stream counters (subscriber leases and gaps).
    counters: crate::observability::LifecycleCounters,
}

impl StreamHub {
    pub(super) fn sender(&self) -> broadcast::Sender<StreamEvent> {
        self.sender.clone()
    }

    pub(super) fn tail(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.tail)
    }

    /// 活动接收端数；`sender` 只被这个 hub 与 ItemLog 克隆，不参与计数。
    pub(super) fn receiver_count(&self) -> usize {
        self.sender.receiver_count()
    }

    /// 注册一个接收端并检查每会话预算。
    ///
    /// 预算按接收端计数而不是单独的 lease：接收端 drop 即归还名额，没有
    /// “忘记释放”的路径。先订阅再读计数，并发注册最多只会多拒绝一个。
    /// `on_release` 让执行者把接收端生命周期计入活动凭证。
    fn register(
        &self,
        limit: usize,
        on_release: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<SubscriptionStream, SwarmError> {
        let live = self.sender.subscribe();
        if self.sender.receiver_count() > limit.max(1) {
            return Err(SwarmError::subscription_budget_exhausted());
        }
        let stream = SubscriptionStream::ending(live, self.end.subscribe())
            .with_lag_counter(self.counters.clone());
        Ok(match on_release {
            Some(on_release) => stream.with_release(on_release),
            None => stream,
        })
    }
}

impl AcpSwarmService {
    /// One scoped subscription proof, released when the last receiver of this
    /// stream goes away.
    fn subscription_release(&self) -> Arc<dyn Fn() + Send + Sync> {
        let lease = self.activity.acquire(ActivityKind::Subscription);
        let slot = Mutex::new(Some(lease));
        Arc::new(move || {
            // `Fn` may run more than once; only the first call owns a lease.
            drop(slot.lock().take());
        })
    }

    /// Active receiver count of the key's current hub; a hub of another key
    /// cannot be owned by this executor, so it counts as zero.
    pub(super) fn subscription_receiver_count(&self, logical_id: &str) -> usize {
        self.hub
            .lock()
            .as_ref()
            .filter(|hub| hub.logical_id == logical_id)
            .map_or(0, StreamHub::receiver_count)
    }

    /// The SSE channel and tail of one session generation.
    pub(super) fn hub_for(&self, logical_id: &str) -> StreamHub {
        let mut hub = self.hub.lock();
        if let Some(current) = hub.as_ref().filter(|hub| hub.logical_id == logical_id) {
            return current.clone();
        }
        let (sender, _receiver) = broadcast::channel(self.config.channel_capacity.max(1));
        let (end, _receiver) = watch::channel(None);
        let created = StreamHub {
            logical_id: logical_id.to_owned(),
            sender,
            tail: Arc::new(AtomicU64::new(0)),
            end,
            counters: self.counters.clone(),
        };
        *hub = Some(created.clone());
        created
    }

    /// End the key's current stream generation (delete, sleep, process exit).
    ///
    /// A host replacement keeps the hub: the next `ItemLog` uses the same
    /// sender and tail, so a subscriber follows the new generation.
    /// Subscribers see one terminal `gap` (with `reason`) and EOF on their next
    /// poll instead of waiting for every writer clone of the broadcast sender to
    /// be dropped.
    pub(crate) fn end_hub(&self, logical_id: &str, reason: GapReason) {
        let mut hub = self.hub.lock();
        if hub.as_ref().is_some_and(|hub| hub.logical_id == logical_id) {
            if let Some(current) = hub.take() {
                self.counters.gap_recorded(reason);
                let _ = current.end.send(Some(reason));
            }
        }
    }

    /// The actor's `GET /events` entry: a cursor replays an existing session,
    /// no cursor subscribes to the tail and is allowed before the row exists.
    #[cfg(feature = "rivet")]
    pub(crate) async fn open_actor_stream(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        let mode = match start.cursor() {
            Some(_) => RegisterMode::Existing,
            None => RegisterMode::PreSubscribe,
        };
        self.open_subscription(logical_id, start, mode).await
    }

    /// Register one subscription, then read its backlog.
    ///
    /// Receiver first, start fixed by the caller, budget checked before any
    /// store read: a concurrent append cannot fall between replay and live
    /// delivery, and a rejected registration owns no channel.
    pub(super) async fn open_subscription(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
        mode: RegisterMode,
    ) -> Result<EventSubscription, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        // A cold-key subscription shares the bounded admission with create and
        // attach; a live key never queues behind a burst.
        let _admission = self.admit_cold_key(logical_id).await?;
        let (hub, live) = match mode {
            RegisterMode::Existing => {
                self.activate().await?;
                // 删除与新宿主装配互斥；未知会话在分配通道前失败，注册也
                // 在同一段排斥内完成，避免返回一个刚被结束的代次。
                let _structure = self.structure.lock().await;
                self.require_row(logical_id).await?;
                let hub = self.hub_for(logical_id.as_str());
                let live =
                    hub.register(self.max_subscriptions, Some(self.subscription_release()))?;
                (hub, live)
            }
            RegisterMode::PreSubscribe => {
                let hub = self.hub_for(logical_id.as_str());
                let live =
                    hub.register(self.max_subscriptions, Some(self.subscription_release()))?;
                (hub, live)
            }
        };
        let backlog = match mode {
            RegisterMode::Existing => {
                let backlog = self.subscribe_backlog(logical_id, start).await?;
                hub.tail
                    .fetch_max(self.last_seq(logical_id).await?, Ordering::Relaxed);
                backlog
            }
            RegisterMode::PreSubscribe => {
                // Best effort: a new session has no items; an existing one may
                // have history from before this stream was opened.
                if let Ok(last_seq) = self.store.swarm_last_seq(logical_id.as_str()).await {
                    hub.tail.fetch_max(last_seq, Ordering::Relaxed);
                }
                Vec::new()
            }
        };
        Ok(EventSubscription::starting_at(
            backlog,
            live,
            hub.tail(),
            start.cursor().map_or(0, |cursor| cursor.value()),
        ))
    }

    /// Backlog shared by every SSE subscriber (ACP `subscribe` and the actor's
    /// production `GET /events`).
    ///
    /// Order is part of the contract:
    ///
    /// 1. settle approvals whose host wait already expired **before** the
    ///    replay window is read, so a dead `pending` row cannot be projected as
    ///    a current action;
    /// 2. replay the persisted rows after the cursor;
    /// 3. append the current `required_actions` snapshot. A cursor that points
    ///    after the opening approval row would otherwise never re-learn a
    ///    still-answerable action. The snapshot reuses the live `event_id`
    ///    (the oldest pending row's `seq`), so replay and this frame dedupe.
    pub(crate) async fn subscribe_backlog(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<Vec<StreamEvent>, SwarmError> {
        self.ensure_key(logical_id.as_str())?;
        let runtime = self.slot_for(logical_id);
        if let Some(runtime) = &runtime {
            runtime.log.settle_expired_approvals().await?;
        }
        let mut backlog = self.replay_after(logical_id, start).await?;
        if let Some(runtime) = &runtime {
            if let Some(snapshot) = runtime.log.approval_snapshot_event().await {
                backlog.push(StreamEvent::Official(snapshot));
            }
        }
        Ok(backlog)
    }
}
