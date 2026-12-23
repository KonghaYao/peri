//! ACP notifier——AcpNotification → AcpEventData 转换器。
//!
//! 直接在 notifier 内完成 DTO 转换，产出的 `AcpEventData` 立即送入 `spawn_acp_bridge`。
//! - **以 session/update 为流式主通道**：ACP 服务端的高频流式事件
//!   （agent_message_chunk / agent_thought_chunk / tool_call_update）
//!   通过标准 `session/update` 携带，在 `handle_session_update` 中转换为
//!   `AcpEventData` 变体推入双 bridge channel。
//! - **usage_update**：token 消耗通过标准 session/update 的 `usage_update` tag
//!   携带；root usage 更新 spinner，并把本次请求的 cache observation（包括显式
//!   零命中）转为 session-enveloped `CacheUsageUpdated`；bridge 在每次 root
//!   usage_update 上计算覆盖率并在开启配置时注入警告。
//!   auxiliary usage 不产生父 turn 的 cache 提示。
//! - **AgentEvent DTO 已接入**：`peri/agent_event` 携带的 AcpEvent 变体
//!   （SubagentStarted/SubagentStopped/TurnSuspended/RewindCompleted/...）
//!   通过 `convert_agent_event` 转换为 AcpEventData 推入双 bridge channel。
//!   未映射变体（StateSnapshot/BgToolStep/ContextWarning/...）
//!   保持静默丢弃，S5+ 迭代扩展。
//!
//! 私有模块解码 DTO；本任务顺序发布 commands/plan/spinner 状态后推入 bridge，
//! 并在 transport 关闭时复位连接相关 UI 状态。

/// 解码一条**历史投影**子项（历史页 `subItems[].update`）为回放语义事件。
///
/// 形状解释与实时 `session/update` 共用一份实现（[`session_update`]），但强制走回放
/// 分支：历史页子项本来就是历史，不能因为 wire 上缺少 `periReplay` 标记就落成流式变体
/// （那会把历史当成正在产出的内容）。`token_count` 与历史投影无关，丢弃。
pub(crate) fn decode_history_sub_item(update: &Value) -> Option<AcpEventData> {
    let params = serde_json::json!({ "update": update });
    session_update::decode_stream_update_with(&params, "", true).event
}

use super::{agent_event, interaction, session_update};

use crate::acp_client::{AcpNotification, AcpTuiClient, InteractionOwner};
use crate::i18n;
use crate::kit::acp_types::{AcpEventData, AcpEventWithEpoch};

use crate::kit::program_status::{self, ProgramStatus};

use peri_acp::event::AcpEvent;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// notifier 的 bridge 出口。
///
/// 生产使用 [`BridgeSink::ordered`]：恢复视图、旧流重放与实时通知都先进入同一条
/// `LOCAL_EVENT_TX` FIFO，再由唯一 forwarder 串行写入有界 bridge；入队顺序即渲染
/// 顺序，实时通知不会越过尚未转发完的重放事件。测试可直接接 bridge channel，
/// 只验证解码语义。
#[derive(Clone)]
pub enum BridgeSink {
    Ordered(mpsc::UnboundedSender<AcpEventWithEpoch>),
    Direct(mpsc::Sender<AcpEventWithEpoch>),
}

impl BridgeSink {
    /// 生产入口：与 `LOCAL_EVENT_TX` 共用同一条本地队列。
    pub fn ordered(tx: mpsc::UnboundedSender<AcpEventWithEpoch>) -> Self {
        Self::Ordered(tx)
    }

    /// 直接写入 bridge（测试或没有本地队列的场景）。
    pub fn direct(tx: mpsc::Sender<AcpEventWithEpoch>) -> Self {
        Self::Direct(tx)
    }

    /// 送入 bridge 入口；`Err` 表示消费端已关闭（交互需要据此拒绝）。
    pub(crate) async fn send(&self, event: AcpEventWithEpoch) -> Result<(), String> {
        match self {
            Self::Ordered(tx) => tx.send(event).map_err(|error| error.to_string()),
            Self::Direct(tx) => tx.send(event).await.map_err(|error| error.to_string()),
        }
    }
}

/// 启动 kit ACP notifier 后台任务。
///
/// 从 `notification_rx` 读取 `AcpNotification`，把可识别的流式事件转换为
/// `AcpEventData` 推入 `sink`，由 `spawn_acp_bridge` 消费并写入 Atom。
///
/// 通道关闭（transport 断开）或 shutdown 触发时干净退出。
pub fn spawn_kit_notifier(
    notification_rx: mpsc::Receiver<AcpNotification>,
    sink: BridgeSink,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    spawn_kit_notifier_inner(notification_rx, sink, shutdown, None)
}

/// Interactive notifier variant. A registered reverse interaction that cannot
/// enter the bridge is claimed and cancelled instead of remaining orphaned.
pub fn spawn_kit_notifier_with_client(
    notification_rx: mpsc::Receiver<AcpNotification>,
    sink: BridgeSink,
    shutdown: CancellationToken,
    client: AcpTuiClient,
) -> tokio::task::JoinHandle<()> {
    spawn_kit_notifier_inner(notification_rx, sink, shutdown, Some(client))
}

pub(super) fn spawn_kit_notifier_inner(
    mut notification_rx: mpsc::Receiver<AcpNotification>,
    sink: BridgeSink,
    shutdown: CancellationToken,
    client: Option<AcpTuiClient>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    debug!("kit ACP notifier: shutdown signal received, exiting");
                    break;
                }
                n = notification_rx.recv() => {
                    match n {
                        Some(notif) => {
                            if let Some(owner) = forward_notification(&sink, notif).await
                                && let Some(client) = &client
                            {
                                client.reject_interaction(&owner).await;
                            }
                        }
                        None => {
                            debug!("kit ACP notifier: notification channel closed (transport disconnected)");
                            // Issue 2026-08-05: 事件流中断兜底复位。
                            // transport 死亡后不再有任何事件到达，is_loading 的所有
                            // 复位路径都依赖事件，会永久卡 true 锁死 TUI（Ctrl+C 退出、
                            // /exit、/clear 全被 loading 门禁拦截）。此处直接复位 atom：
                            // 清 loading + 排队输入 + 提示断连（app-agent-disconnected
                            // 文案此前在 FTL 中存在但零引用，此处接上）。
                            ACP_STATE.state().write().is_loading = false;
                            INPUT_BUFFER.state().write().clear();
                            *NOTIFICATION.state().write() = Some(crate::kit::atoms::Notification {
                                message: i18n::tr("app-agent-disconnected"),
                                until: peri_time::monotonic_now() + std::time::Duration::from_secs(5),
                            });
                            RENDER_HEARTBEAT.set(RENDER_HEARTBEAT.get().wrapping_add(1));
                            program_status::publish(ProgramStatus::Error);
                            break;
                        }
                    }
                }
            }
        }
    })
}

/// 把单条 `AcpNotification` 转换并推入 bridge channel。
///
/// 设计决策：session/update 是流式主通道（agent_message_chunk / tool_call_update 等），
/// AgentDone 保留已有 requestId，AgentEvent 通过 `convert_agent_event` 转换。
pub(super) async fn forward_notification(
    sink: &BridgeSink,
    n: AcpNotification,
) -> Option<InteractionOwner> {
    let (child_origin, view_epoch, n) = match n {
        AcpNotification::ChildEvent {
            origin,
            view_epoch,
            notification,
        } => (Some(origin), view_epoch, *notification),
        other => (None, crate::kit::atoms::BRIDGE_RESET_COUNTER.get(), other),
    };
    let wrap_with_session = |event: AcpEventData, session_id: String| AcpEventWithEpoch {
        event,
        active_session_id: session_id,
        child_origin: child_origin.clone(),
        view_epoch,
    };

    match n {
        AcpNotification::ChildEvent { .. } => {
            warn!("nested child notification envelope rejected");
        }
        AcpNotification::UnstableEvent {
            session_id,
            event,
            data,
        } => {
            let decoded = AcpEventData::decode(&event, data.clone());
            if matches!(decoded, AcpEventData::Unknown { .. }) {
                debug!(event = %event, "kit ACP notifier: unknown unstable_event, dropping");
                return None;
            }
            // 回放条目位置标记与 `session/update` 路径同一份提取（`_meta` 或 data 顶层）；
            // reminder 的戳摊在 data 顶层（`session_restore` 与 session/update 同一份拼装）。
            // 必须先于内容事件到达桥接任务：没有它，首屏「自有条目只有 reminder」时区间
            // 索引为空，更早历史会被插到继承前缀之前（REQ-H01-6、A20）。
            if let Some((entry_id, position)) = session_update::decode_entry_marks(&data) {
                let mark = AcpEventWithEpoch {
                    child_origin: None,
                    view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
                    event: AcpEventData::ReplayEntryMarked { entry_id, position },
                    active_session_id: session_id.clone(),
                };
                if let Err(e) = sink.send(mark).await {
                    warn!(error = %e, "kit ACP notifier: sink closed, dropping entry mark");
                }
            }
            let wrapped = wrap_with_session(decoded, session_id);
            if let Err(e) = sink.send(wrapped).await {
                warn!(error = %e, "kit ACP notifier: sink closed, dropping event");
            }
        }
        // kit notifier: extract AvailableCommandsUpdate / plan / streaming
        // from SessionUpdate.
        AcpNotification::SessionUpdate { session_id, params } => {
            if let Some(decoded) = handle_session_update(params, sink, &session_id).await {
                let wrapped = wrap_with_session(decoded, session_id);
                if let Err(e) = sink.send(wrapped).await {
                    warn!(error = %e, "kit ACP notifier: sink closed, dropping session/update streaming event");
                }
            }
        }
        AcpNotification::AgentDone {
            session_id,
            stop_reason,
            request_id,
        } => {
            let decoded = if stop_reason == "cancelled" {
                AcpEventData::TurnInterrupted {
                    reason: "user cancelled".into(),
                    // 透传被中断 turn 的 requestId——bridge 据此识别事件所属 turn，
                    // 丢弃早于当前 turn 的 stale 取消事件（Issue 2026-08-05）。
                    request_id,
                }
            } else if request_id.is_some() {
                AcpEventData::AgentDone { request_id }
            } else {
                AcpEventData::TurnDone
            };
            let wrapped = wrap_with_session(decoded, session_id);
            if let Err(e) = sink.send(wrapped).await {
                warn!(error = %e, "kit ACP notifier: sink closed, dropping agent done");
            }
        }
        AcpNotification::Elicitation {
            owner,
            request_id_json,
            params,
        } => {
            let rejected_owner = owner.clone();
            if !interaction::handle_elicitation(owner, request_id_json, &params, sink).await {
                return Some(rejected_owner);
            }
        }
        // peri/agent_event → AcpEvent → AcpEventData 转换
        // SubagentStarted/SubagentStopped 首先映射至此通道；通过 convert_agent_event
        // 转换为 kit 层 DTO 后推送（与 UnstableEvent 路径形成双通道冗余）。
        AcpNotification::AgentEvent { session_id, event } => {
            if let Some(decoded) = convert_agent_event(event) {
                let wrapped = wrap_with_session(decoded, session_id);
                if let Err(e) = sink.send(wrapped).await {
                    warn!(error = %e, "kit ACP notifier: sink closed, dropping AgentEvent");
                }
            }
        }
        AcpNotification::PredictionReady {
            session_id,
            text,
            actions,
        } => {
            // M4: PredictionReady 不再被丢弃，转换为 AcpEventData::Prediction 推入 bridge channel。
            // dispatch_and_notify 仅写入 PREDICTION atom（input_area 订阅显示），不调
            // push_view_models。
            use peri_acp_types::event_data::Prediction;
            let decoded = AcpEventData::Prediction(Prediction { text, actions });
            let wrapped = wrap_with_session(decoded, session_id);
            if let Err(e) = sink.send(wrapped).await {
                warn!(error = %e, "kit ACP notifier: sink closed, dropping prediction");
            }
        }
        AcpNotification::RequestPermission {
            owner,
            request_id_json,
            params,
        } => {
            let rejected_owner = owner.clone();
            if !interaction::handle_request_permission(owner, request_id_json, &params, sink).await
            {
                return Some(rejected_owner);
            }
        }
        AcpNotification::InteractionTerminal { owner, outcome } => {
            let wrapped = wrap_with_session(
                AcpEventData::InteractionTerminal { owner, outcome },
                String::new(),
            );
            if let Err(error) = sink.send(wrapped).await {
                warn!(error = %error, "kit ACP notifier: bridge closed, dropping interaction terminal");
            }
        }
        AcpNotification::HistoryCommitted { session_id, params } => {
            match crate::kit::history_window::HistoryCommitInfo::decode(&params) {
                Some(info) => {
                    let wrapped =
                        wrap_with_session(AcpEventData::HistoryCommitted(info), session_id);
                    if let Err(e) = sink.send(wrapped).await {
                        warn!(error = %e, "kit ACP notifier: sink closed, dropping history commit");
                    }
                }
                None => {
                    warn!("kit ACP notifier: history_committed payload is malformed, dropping");
                }
            }
        }
        AcpNotification::HistoryLoadCompleted {
            session_id,
            load_generation,
        } => {
            let wrapped = wrap_with_session(
                AcpEventData::HistoryLoadCompleted {
                    session_id: session_id.clone(),
                    epoch: None,
                    load_generation: Some(load_generation),
                },
                session_id,
            );
            if let Err(e) = sink.send(wrapped).await {
                warn!(error = %e, "kit ACP notifier: sink closed, dropping history completion");
            }
        }
        AcpNotification::Peri { .. } | AcpNotification::Other { .. } => {
            debug!("kit ACP notifier: notification variant not yet handled, dropping");
        }
    }
    None
}

/// Preserve legacy context publication at the same synchronous dispatch boundary.
pub(super) fn convert_agent_event(event: AcpEvent) -> Option<AcpEventData> {
    match event {
        // StateSnapshotMeta：更新 CONTEXT_USAGE atom（供 composer footer 显示）。
        // budget_pct 缺失（首轮/token_tracker 无 last_usage）时保留进入会话时的
        // 已保存值，不得写成 0%。
        AcpEvent::StateSnapshotMeta {
            total_tokens,
            context_total_tokens,
            budget_pct,
            ..
        } => {
            crate::kit::context_usage::apply_state_snapshot(
                total_tokens,
                budget_pct.is_some(),
                context_total_tokens,
            );
            None
        }
        event => agent_event::decode_agent_event(event),
    }
}

/// Apply status updates before returning the event to the bridge sender.
/// Decoding is pure; commands, plan, and spinner publication stay synchronous here.
pub(super) async fn handle_session_update(
    params: Value,
    sink: &BridgeSink,
    session_id: &str,
) -> Option<AcpEventData> {
    let update = params.get("update")?;
    let tag = update.get("sessionUpdate").and_then(Value::as_str);
    // F2b：带 `_meta["peri.delivery"]` 的 transcript 更新先过接纳门；没有元数据的
    // V1 路径直接放行。判定必须在 decode / bridge send 之前，跳过即整条不渲染。
    if crate::kit::history_v2::live::gate_session_update(session_id, tag, &params)
        == crate::kit::history_v2::live::LiveGate::Skip
    {
        return None;
    }
    match tag {
        Some("available_commands_update") => {
            let entries = session_update::decode_commands(update)?;
            let len = entries.len();
            *AVAILABLE_SLASH_COMMANDS.state().write() = entries;
            crate::kit::input_area::refresh_slash_items();
            debug!(
                "kit ACP notifier: updated AVAILABLE_SLASH_COMMANDS ({})",
                len
            );
            None
        }
        Some("plan_update") => {
            debug!(update = %update, "handle_session_update: plan tag matched");
            crate::kit::acp_events::handle_plan_update(update);
            None
        }
        _ => {
            let decoded = session_update::decode_stream_update(&params, session_id);
            if let Some(token_count) = decoded.token_count {
                *SPINNER_TOKEN_COUNT.state().write() = token_count;
            }
            if decoded.event.is_some()
                && let Some((entry_id, position)) = session_update::decode_entry_marks(update)
            {
                // 条目位置标记必须先于内容事件到达桥接任务：桥接用它登记该条目的
                // 展示区间（首屏区间索引的唯一来源，见 `history_paging`）。
                let mark = AcpEventWithEpoch {
                    child_origin: None,
                    view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
                    event: AcpEventData::ReplayEntryMarked { entry_id, position },
                    active_session_id: session_id.to_string(),
                };
                if let Err(e) = sink.send(mark).await {
                    warn!(error = %e, "kit ACP notifier: sink closed, dropping entry mark");
                }
            }
            decoded.event
        }
    }
}

use crate::kit::atoms::ACP_STATE;

use crate::kit::atoms::AVAILABLE_SLASH_COMMANDS;

use crate::kit::atoms::INPUT_BUFFER;

use crate::kit::atoms::NOTIFICATION;

use crate::kit::atoms::RENDER_HEARTBEAT;

use crate::kit::atoms::SPINNER_TOKEN_COUNT;

/// initial 失败恢复旧窗口时，把暂存按 seq 并入该窗口并解码为 bridge 事件。
///
/// 与 [`replay_pending_initial`] 的区别：这里直接修改调用方持有的已发布旧窗口，
/// 不读取也不发布 atom；调用方负责先把恢复后的状态送回视图，再发送返回的事件，
/// 保持「视图先于尾部事件」的既有顺序。重复调用不会重复渲染（暂存已取走）。
#[cfg(test)]
pub(crate) fn replay_pending_into(
    state: &mut crate::kit::history_v2::HistoryV2State,
) -> Vec<AcpEventWithEpoch> {
    let (events, replay) = replay_pending_into_guarded(state);
    if let Some(replay) = replay {
        replay.finish();
    }
    events
}

/// 与 [`replay_pending_into`] 相同，但把暂存槽的独占权交还调用方。
///
/// 调用方必须在恢复状态发布、视图与返回事件派发完成后再 `finish`，否则新通知
/// 会在「取走暂存」与「发布恢复后高水位」之间被直接接纳，造成丢更新或乱序。
pub(crate) fn replay_pending_into_guarded(
    state: &mut crate::kit::history_v2::HistoryV2State,
) -> (
    Vec<AcpEventWithEpoch>,
    Option<crate::kit::history_v2::live::PendingReplay>,
) {
    let Some(session_id) = state.session_id.clone() else {
        return (Vec::new(), None);
    };
    let Some(mut replay) = crate::kit::history_v2::live::begin_pending_replay(&session_id) else {
        return (Vec::new(), None);
    };
    let accepted = crate::kit::history_v2::live::merge_pending_updates(state, replay.drain());
    let events = accepted
        .into_iter()
        .flat_map(|(_, params)| decode_live_update(&params, &session_id))
        .collect();
    (events, Some(replay))
}

/// 测试辅助：重放暂存并立即释放暂存槽（生产路径见
/// [`replay_pending_initial_guarded`]）。
///
/// 只重放与当前窗口 `paging.live.streamId` 相同的 stream；每条先走与实时路径相同
/// 的接纳门，只有连续的 `Accepted` 才解码为 bridge 事件。
#[cfg(test)]
pub(crate) fn replay_pending_initial(
    state: &crate::kit::history_v2::HistoryV2State,
) -> Vec<AcpEventWithEpoch> {
    let (events, replay) = replay_pending_initial_guarded(state);
    if let Some(replay) = replay {
        replay.finish();
    }
    events
}

/// 与 [`replay_pending_initial`] 相同，但把暂存槽的独占权交还调用方。
///
/// 调用方必须先 dispatch（写入 `LOCAL_EVENT_TX`）再 `finish`：实时通知与重放共享
/// 同一条 FIFO，只有重放先入队、后释放暂存槽，后续被接纳的实时通知才不会越序。
pub(crate) fn replay_pending_initial_guarded(
    state: &crate::kit::history_v2::HistoryV2State,
) -> (
    Vec<AcpEventWithEpoch>,
    Option<crate::kit::history_v2::live::PendingReplay>,
) {
    let Some(session_id) = state.session_id.as_deref() else {
        return (Vec::new(), None);
    };
    let Some(stream_id) = state
        .window
        .as_ref()
        .and_then(|window| window.paging.live.stream_id.as_deref())
    else {
        return (Vec::new(), None);
    };
    // 恢复期间握住暂存槽：新事件不能绕过暂存直接写入旧高水位。
    let Some(mut replay) = crate::kit::history_v2::live::begin_pending_replay(session_id) else {
        return (Vec::new(), None);
    };
    let mut events = Vec::new();
    for (meta, params) in replay.drain() {
        if meta.stream_id != stream_id {
            debug!(
                session_id = %session_id,
                expected = %stream_id,
                received = %meta.stream_id,
                "history v2: dropping buffered update from a stale stream"
            );
            continue;
        }
        match crate::kit::history_v2::live::admit_live_delivery(session_id, &meta) {
            crate::kit::history_v2::live::HistoryV2LiveAdmission::Accepted { .. } => {
                events.extend(decode_live_update(&params, session_id));
            }
            admission => {
                debug!(
                    session_id = %session_id,
                    seq = meta.seq.get(),
                    ?admission,
                    "history v2: buffered live update not replayed"
                );
            }
        }
    }
    (events, Some(replay))
}

/// 与实时 notifier 同一套解码：条目位置标记先于内容事件。
fn decode_live_update(params: &Value, session_id: &str) -> Vec<AcpEventWithEpoch> {
    let Some(update) = params.get("update") else {
        return Vec::new();
    };
    let decoded = session_update::decode_stream_update(params, session_id);
    let Some(event) = decoded.event else {
        return Vec::new();
    };
    let mut events = Vec::new();
    if let Some((entry_id, position)) = session_update::decode_entry_marks(update) {
        events.push(AcpEventWithEpoch {
            child_origin: None,
            view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
            event: AcpEventData::ReplayEntryMarked { entry_id, position },
            active_session_id: session_id.to_string(),
        });
    }
    events.push(AcpEventWithEpoch {
        child_origin: None,
        view_epoch: crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
        event,
        active_session_id: session_id.to_string(),
    });
    events
}

/// 把重放事件按顺序送入唯一的事件 FIFO（与 `HistoryV2ViewChanged`、实时通知共用）。
pub(crate) fn dispatch_local_events(events: Vec<AcpEventWithEpoch>) {
    if events.is_empty() {
        return;
    }
    let Some(tx) = crate::kit::atoms::local_event_tx() else {
        debug!(
            count = events.len(),
            "history v2: local event queue unavailable; replayed live updates dropped"
        );
        return;
    };
    for event in events {
        if tx.send(event).is_err() {
            debug!("history v2: local event queue closed; stopping replay");
            break;
        }
    }
}

#[cfg(test)]
mod execution_done_test {
    use crate::acp_client::AcpNotification;
    use crate::kit::acp_types::{AcpEventData, AcpEventWithEpoch};
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn test_agent_done_preserves_request_id_for_bridge() {
        let (tx, mut rx) =
            mpsc::channel::<AcpEventWithEpoch>(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
        super::forward_notification(
            &super::BridgeSink::direct(tx),
            AcpNotification::AgentDone {
                session_id: "s1".into(),
                stop_reason: "end_turn".into(),
                request_id: Some("execution".into()),
            },
        )
        .await;
        assert!(
            matches!(rx.try_recv().expect("agent done preserves request id for bridge: the fixture channel must exchange its expected message"), AcpEventWithEpoch {
            event: AcpEventData::AgentDone { request_id: Some(id) }, active_session_id, ..
        } if id == "execution" && active_session_id == "s1")
        );
    }
}
