//! EventBus 转发器（v2 → ExecutorEvent）公共抽取。
//!
//! 主 executor（`peri-agent::session::exec`）与 workflow agent（`peri-agent::
//! agent::workflow`，p1-wa 归位）原先各自维护一份完全相同的 `tokio::spawn` +
//! biased `select!` 循环，仅 "消费 ExecutorEvent 后做什么" 不同。本模块封装
//! 循环骨架，调用方通过 `on_event: F` 闭包注入目标行为：
//!
//! - 主 executor 端：`|ev| { event_tx.send(ev) }`（投递到 mpsc，由 `spawn_event_pump` 消费）
//! - workflow_agent 端：`|ev| { event_handler.on_event(ev) }`（直接调用 handler；
//!   ACP 宿主经 `ForwarderLauncherFn` 注入，workflow 专用 launcher 见
//!   `host/workflow_agent.rs`）
//!
//! ## 关键不变量（修改者必读）
//!
//! - **render 通道（含 StepCommitted）必须先于 State 通道被消费**：跨通道 biased `select!`
//!   只保证单次迭代内的优先级，不保证跨迭代——若 iter2 的 TextChunk 先于 iter1 的
//!   StepCommitted 被消费，会污染 partial，渲染出 "新文本在旧工具之前" 的错乱。因此
//!   `biased` 指令不可移除，`render_rx` 分支必须排在 `state_rx` 之前。
//! - **observe_rx 使用 broadcast channel**：需同时处理 `Lagged`（仅 warn，不 panic）与
//!   `Closed`（break 退出）。
//! - **三通道全部关闭时 task 自动退出**：`else => break` 防止 task 泄漏。

use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::event_v2;
use peri_acp_types::event_v2::EventHandles;
use peri_acp_types::identity::EventDeliveryClass;
use peri_acp_types::runtime::UnstampedEvent;

use peri_agent::agent::LangfuseBridgeLike;
use peri_controller::langfuse::bridge::LangfuseBridge;

/// 从协议载荷提取 message_id：chunk 保留消息级身份，工具事件由 attempt_id 派生；
/// 提取结果作为 envelope 身份的一部分。
fn extract_message_id(event: &ExecutorEvent) -> Option<String> {
    match event {
        ExecutorEvent::TextChunk { message_id, .. }
        | ExecutorEvent::AiReasoning { message_id, .. }
        | ExecutorEvent::ToolStart { message_id, .. }
        | ExecutorEvent::ToolEnd { message_id, .. } => Some(message_id.as_uuid().to_string()),
        _ => None,
    }
}

/// 启动 EventBus forwarder task。
///
/// 消费 `handles` 内三层 v2 事件（render / state / observe），经协议序列化面映射
/// （`event_v2::*_event_to_executor`）转为 [`ExecutorEvent`]，然后调用 `on_event`
/// 闭包投递到调用方指定的目标。
///
/// **事件三层化（3.0 M-event-chain）**：闭包签名携带 `UnstampedEvent`（事件源
/// 身份：attempt_id / agent_id / message_id / delivery_class）与事件载荷。
/// 调用方（ACP 发射点）应把两者交给 Controller（`Controller::publish_event`）
/// 统一发射——Controller 经 Runtime 补打 session_id / session_seq 后广播，
/// ACP 协议化消费侧从 `Controller::subscribe` 订阅（不再直连
/// Agent EventBus）。
///
/// v2_tx 双轨（v2 事件直连 TUI）已随
/// `2026-08-05-3.0-m-event-chain-canonical.md` 下线：TUI 事件仅经本 forwarder
/// 的 ACP 协议化路径，不再有第二套扇出。
///
/// # 参数
///
/// - `handles`：v2 [`EventHandles`]（调用方取出所有权后传入，本函数内部 `mut` 消费）
/// - `on_event`：每条映射后的 `ExecutorEvent` + 事件源身份的消费闭包。
///   签名 `Fn(UnstampedEvent, ExecutorEvent) + Send + Sync + 'static`
/// - `bridge`：统一 Langfuse 桥接器。`None` 表示遥测禁用。
///
/// # 返回
///
/// forwarder task 的 [`tokio::task::JoinHandle`]。turn-producing 调用方必须在
/// producer drop 后 await 它，才能让 final observe usage 先于 terminal；仅纯测试/
/// 非终态旁路可选择不等待。
///
/// # 不变量
///
/// 见模块顶部文档——biased select 顺序、render 先于 state、observe Lagged 容错。
pub fn spawn_eventbus_forwarder<F>(
    handles: EventHandles,
    on_event: F,
    bridge: Option<LangfuseBridge>,
) -> tokio::task::JoinHandle<()>
where
    F: Fn(UnstampedEvent, ExecutorEvent) + Send + Sync + 'static,
{
    tokio::spawn(forward_eventbus(handles, on_event, bridge))
}

pub(crate) async fn forward_eventbus<F>(
    mut handles: EventHandles,
    on_event: F,
    bridge: Option<LangfuseBridge>,
) where
    F: Fn(UnstampedEvent, ExecutorEvent) + Send + Sync + 'static,
{
    loop {
        // biased + render 优先：保证 Render 通道（含 StepCommitted）先于 State 通道
        // 被消费，否则 partial 污染（详见模块顶部不变量注释）。
        tokio::select! {
            biased;
            Some(ev) = handles.render_rx.recv() => {
                // [Fix] Phase A 双轨迁移期：render 事件（TextChunk/ToolStarted 等）
                // 不通过 v2_channel 扇出——ACP 路径（render_event_to_executor → event_tx
                // → session/update → acp_notifier → bridge_tx）已完整覆盖所有 render 事件。
                // 双轨扇出导致同一事件被 bridge_tx 接收两次，TextChunk 的 append_text 无
                // 去重保护，产生流式期间 md 重复渲染（文本以字节偏移交错重复）。
                // Langfuse: render 层追踪（TextChunk, BudgetWarning）
                if let Some(ref bridge) = bridge {
                    bridge.process_render_event(&ev);
                }
                let attempt_id = ev.attempt_id().to_string();
                let agent_id = ev.agent_id();
                if let Some(exec_ev) = event_v2::render_event_to_executor(ev) {
                    let source = UnstampedEvent::new(
                        attempt_id,
                        agent_id.to_string(),
                        extract_message_id(&exec_ev),
                        EventDeliveryClass::Critical,
                    );
                    on_event(source, exec_ev);
                }
            }
            Some(ev) = handles.state_rx.recv() => {
                let attempt_id = ev.attempt_id().to_string();
                let agent_id = ev.agent_id();
                if let Some(exec_ev) = event_v2::state_event_to_executor(ev) {
                    let source = UnstampedEvent::new(
                        attempt_id,
                        agent_id.to_string(),
                        extract_message_id(&exec_ev),
                        EventDeliveryClass::Critical,
                    );
                    on_event(source, exec_ev);
                }
            }
            ev_res = handles.observe_rx.recv() => {
                match ev_res {
                    Ok(ev) => {
                        // v2 SubagentStart/Stop 只在 child EventBus emit（经
                        // subagent_event_forwarder 消费并过滤重复转发，防与工具侧
                        // 直发重复，见 subagent_event_forwarder.rs），主 EventBus 上
                        // 不会出现这两个变体，故此处无需过滤。Langfuse 消费在 child
                        // forwarder 侧直达 bridge（C4）。
                        // Langfuse: observe 层追踪（LLM/Tool/Stage/Compact）
                        if let Some(ref bridge) = bridge {
                            // 共享入口在采样后借用请求 Arc，避免在冻结准入前复制上下文。
                            bridge.process_observe_event(&ev);
                        }
                        let attempt_id = ev.attempt_id().to_string();
                        let agent_id = ev.agent_id();
                        if let Some(exec_ev) = event_v2::observe_event_to_executor(ev) {
                            let source = UnstampedEvent::new(
                                attempt_id,
                                agent_id.to_string(),
                                extract_message_id(&exec_ev),
                                EventDeliveryClass::Broadcast,
                            );
                            on_event(source, exec_ev);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!(
                            n,
                            "[eventbus-forwarder] observe_rx lagged, events dropped"
                        );
                    }
                }
            }
            else => break,
        }
    }
}
