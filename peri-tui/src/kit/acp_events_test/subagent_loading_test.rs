use super::AcpEventData;
use super::BridgeState;
use super::CurrentTurn;
use super::SessionPhase;
use super::serial;

#[must_use]
fn make_state(phase: SessionPhase, variant: u8) -> BridgeState {
    BridgeState {
        child_runs: Default::default(),
        variant,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase,
        popup_kind: None,
        generation: 0,
        active_session_id: String::new(),
        compact_just_completed: false,
        last_submitted_text: None,
        last_pushed_text_len: 0,
        last_pushed_reasoning_len: 0,
        last_successful_todos: None,
        todo_baseline_sequence: None,
        next_todo_sequence: 0,
        todo_call_inputs: std::collections::HashMap::new(),
        turn_generation: 0,
        last_prompt_generation: 0,
        current_request_id: None,
        pending_cache_usage: None,
        cache_coverage_warned: false,
        publication_intent: Default::default(),
        folded_history: Default::default(),
        window: Default::default(),
    }
}

/// SubagentStopped 在 TurnDone 之后不应重新激活 loading。
/// 场景：bg subagent 在 TurnDone 归档完成后才触发 SubagentStopped，
/// SubagentStopped 不应将 phase 覆盖为 PromptRunning（不再设 is_loading=true）。
#[test]
#[serial]
fn test_subagent_stopped_after_turn_done_does_not_set_loading() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::Idle, 0);

    // 模拟 TurnDone：归档 + 重置 phase/loading
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert_eq!(
        state.phase,
        SessionPhase::Idle,
        "TurnDone 后 phase 应为 Idle"
    );
    assert!(
        !ACP_STATE.state().read().is_loading,
        "TurnDone 后 is_loading 应为 false"
    );

    // SubagentStopped 到达——不应重新激活 loading
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStopped {
            agent_id: "bg-agent-1".into(),
            result: String::new(),
            is_error: false,
        },
    );

    assert!(
        !ACP_STATE.state().read().is_loading,
        "SubagentStopped after TurnDone: is_loading 应保持 false"
    );
}

/// SubagentStopped 在 TurnSuspended 之后不应重新激活 loading。
#[test]
#[serial]
fn test_subagent_stopped_after_turn_suspended_does_not_set_loading() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::Idle, 0);

    // 模拟 TurnSuspended：归档 + 重置 phase/loading
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnSuspended);
    assert_eq!(
        state.phase,
        SessionPhase::Idle,
        "TurnSuspended 后 phase 应为 Idle"
    );
    assert!(
        !ACP_STATE.state().read().is_loading,
        "TurnSuspended 后 is_loading 应为 false"
    );

    // SubagentStopped 到达——不应重新激活 loading
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStopped {
            agent_id: "bg-agent-2".into(),
            result: String::new(),
            is_error: false,
        },
    );

    assert!(
        !ACP_STATE.state().read().is_loading,
        "SubagentStopped after TurnSuspended: is_loading 应保持 false"
    );
}

/// [回归] bg subagent 信息外溢：TurnSuspended 后 SubAgentAccumulator 被清除，
/// bg 的 TextChunk/ReasoningChunk 不得回退到主 agent 分支（混入主回复气泡）——
/// 与 tool.rs 的 BG_AGENT_IDS 兜底同口径，命中 bg 集合的 chunk 直接跳过。
#[test]
#[serial]
fn test_bg_subagent_chunk_after_turn_suspended_does_not_leak_to_main() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    BG_AGENT_IDS.state().write().clear();
    let mut state = make_state(SessionPhase::Idle, 0);

    // bg subagent 启动（注册 BG_AGENT_IDS + current_turn 组）
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "bg-agent-1".into(),
            agent_name: "researcher".into(),
            is_background: true,
            parent_tool_call_id: None,
        },
    );
    assert!(
        BG_AGENT_IDS.state().read().contains("bg-agent-1"),
        "bg SubagentStarted 应注册 BG_AGENT_IDS"
    );

    // 主 turn 挂起：current_turn.reset() 清除 SubAgentAccumulator（既有语义，
    // flush_current_turn 的 running-subagent 守卫覆盖不到 TurnSuspended）
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnSuspended);
    assert!(
        state.current_turn.subagent_ids().is_empty(),
        "TurnSuspended 后 current_turn 组应被清空（前置条件）"
    );

    // bg 继续流式输出——不得外溢到主文本/主推理
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: "bg leaked text".into(),
            message_id: None,
            agent_id: Some("bg-agent-1".into()),
        }),
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::ReasoningChunk(crate::kit::stream_data::TuiReasoningChunk {
            text: "bg leaked reasoning".into(),
            message_id: None,
            agent_id: Some("bg-agent-1".into()),
        }),
    );
    assert!(
        state.current_turn.text.is_empty(),
        "bg TextChunk 不得进入主 agent 文本（外溢）——实际: {:?}",
        state.current_turn.text
    );
    assert!(
        state.current_turn.reasoning.is_empty(),
        "bg ReasoningChunk 不得进入主 agent 推理（外溢）——实际: {:?}",
        state.current_turn.reasoning
    );

    // 对照组：真实根事件没有 child sourceAgentId，仍正常进入主分支。
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: "main reply".into(),
            message_id: Some("m1".into()),
            agent_id: None, // Root wire events have no child sourceAgentId.
        }),
    );
    assert_eq!(
        state.current_turn.text, "main reply",
        "无 child source 的根文本应正常进入主分支"
    );
    BG_AGENT_IDS.state().write().clear();
}

/// [回归] Issue 2026-08-12：bg subagent 运行期流式事件（TextChunk / ReasoningChunk /
/// ToolStarted / ToolEnded）不得把主 agent 的 phase 从 Idle 拉回 PromptRunning——
/// 主 agent 派发 bg 后已完成回复（TurnSuspended），bg 仍在运行，loading 应保持退出，
/// bg 运行状态由 BG 区域跟踪。主 agent 自身事件不受影响（对照组）。
#[test]
#[serial]
fn test_bg_events_after_turn_suspended_keep_idle_loading() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    BG_AGENT_IDS.state().write().clear();
    let mut state = make_state(SessionPhase::Idle, 0);

    // 前置：bg 启动（注册 BG_AGENT_IDS + SubAgentGroup）→ 主 turn 挂起
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "bg-agent-1".into(),
            agent_name: "researcher".into(),
            is_background: true,
            parent_tool_call_id: None,
        },
    );
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnSuspended);
    assert_eq!(
        state.phase,
        SessionPhase::Idle,
        "前置：TurnSuspended 后 phase 应为 Idle"
    );

    // bg 运行期流式事件全链路到达——phase 不得离开 Idle，is_loading 保持 false
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: "bg text".into(),
            message_id: None,
            agent_id: Some("bg-agent-1".into()),
        }),
    );
    assert_eq!(
        state.phase,
        SessionPhase::Idle,
        "bg TextChunk 不得把 phase 拉回 PromptRunning"
    );
    assert!(
        !ACP_STATE.state().read().is_loading,
        "bg TextChunk 后 is_loading 应保持 false"
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::ReasoningChunk(crate::kit::stream_data::TuiReasoningChunk {
            text: "bg reasoning".into(),
            message_id: None,
            agent_id: Some("bg-agent-1".into()),
        }),
    );
    assert_eq!(
        state.phase,
        SessionPhase::Idle,
        "bg ReasoningChunk 不得把 phase 拉回 PromptRunning"
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::ToolStarted(crate::kit::stream_data::TuiToolStarted {
            agent_id: Some("bg-agent-1".into()),
            tool_name: "Bash".into(),
            tool_id: "bg-tc-1".into(),
            input_summary: "ls".into(),
            raw_input: serde_json::Value::Null,
            origin_message_id: None,
            origin_readable: None,
        }),
    );
    assert_eq!(
        state.phase,
        SessionPhase::Idle,
        "bg ToolStarted 不得把 phase 拉回 PromptRunning"
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::ToolEnded(crate::kit::stream_data::TuiToolEnded {
            images: Vec::new(),
            images_omitted: 0,
            agent_id: Some("bg-agent-1".into()),
            tool_id: "bg-tc-1".into(),
            output_summary: "ok".into(),
            is_error: false,
        }),
    );
    assert_eq!(
        state.phase,
        SessionPhase::Idle,
        "bg ToolEnded 不得把 phase 拉回 PromptRunning"
    );
    assert!(
        !ACP_STATE.state().read().is_loading,
        "bg 全链路事件后 is_loading 应保持 false"
    );

    // 对照组 1：主 agent 自身 chunk 仍正常点亮 phase（从 Idle → PromptRunning）
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: "main reply".into(),
            message_id: Some("m1".into()),
            agent_id: None, // Root wire events have no child sourceAgentId.
        }),
    );
    assert_eq!(
        state.phase,
        SessionPhase::PromptRunning,
        "主 agent chunk 应恢复 PromptRunning（修复不得误伤主 agent 事件）"
    );

    // 对照组 2：sync subagent（不在 BG_AGENT_IDS）的 chunk 路由后仍保持
    // PromptRunning——bg 判定不得误伤 sync subagent。
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "sync-1".into(),
            agent_name: "coder".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: "sync text".into(),
            message_id: None,
            agent_id: Some("sync-1".into()),
        }),
    );
    assert_eq!(
        state.phase,
        SessionPhase::PromptRunning,
        "sync subagent chunk 应保持 PromptRunning（修复不得误伤 sync）"
    );
    BG_AGENT_IDS.state().write().clear();
}

/// SubagentStarted → SubagentStopped 路径（sync subagent）仍保持 loading。
/// 同步 subagent 的 SubagentStarted 已设 phase=PromptRunning，
/// SubagentStopped 不应破坏此状态。
#[test]
#[serial]
fn test_subagent_stopped_after_subagent_started_keeps_loading() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::Idle, 0);

    // SubagentStarted 设置 phase=PromptRunning
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "sync-agent-1".into(),
            agent_name: "researcher".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );
    assert_eq!(
        state.phase,
        SessionPhase::PromptRunning,
        "SubagentStarted 后 phase 应为 PromptRunning"
    );
    assert!(
        ACP_STATE.state().read().is_loading,
        "SubagentStarted 后 is_loading 应为 true"
    );

    // SubagentStopped 到达——应保持 loading
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStopped {
            agent_id: "sync-agent-1".into(),
            result: String::new(),
            is_error: false,
        },
    );

    assert!(
        ACP_STATE.state().read().is_loading,
        "SubagentStopped after SubagentStarted: is_loading 应保持 true"
    );
}

/// PromptSubmitted 事件应设 phase=PromptRunning + variant=1，
/// push_acp_state 派生 is_loading=true。
#[test]
#[serial]
fn test_prompt_submitted_sets_loading() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::Idle, 0);

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::PromptSubmitted {
            request_id: Some("rid-1".into()),
        },
    );

    assert_eq!(state.phase, SessionPhase::PromptRunning);
    assert_eq!(state.variant, 1);
    assert!(ACP_STATE.state().read().is_loading);
    // 返工：PromptSubmitted 记录 current_request_id 与 last_prompt_generation 快照
    assert_eq!(state.current_request_id.as_deref(), Some("rid-1"));
    assert_eq!(state.last_prompt_generation, state.turn_generation);
}

/// S4.2: LocalLoadingReset（cancel / /clear / prompt 失败兜底注入的内部事件）
/// 应将 phase 从 PromptRunning 复位为 Idle 并重推 ACP_STATE——修复
/// cancel_consumer 直接写 ACP_STATE 与 bridge phase 派生不同步（取消后
/// push_acp_state 用 phase 重算 is_loading=true 造成 loading 闪回）。
/// 幂等：phase 非 PromptRunning 时 no-op。
#[test]
#[serial]
fn test_loading_reset_event_resets_phase() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();

    let mut state = make_state(SessionPhase::Idle, 1);
    // 前置：PromptSubmitted 使 bridge 进入 PromptRunning，ACP_STATE 派生 loading
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::PromptSubmitted {
            request_id: Some("r1".into()),
        },
    );
    assert!(
        ACP_STATE.state().read().is_loading,
        "前置：PromptSubmitted 后 is_loading=true"
    );

    // 取消：LocalLoadingReset → phase 复位 + is_loading=false
    super::dispatch_and_notify(&mut state, &AcpEventData::LocalLoadingReset);

    assert_eq!(
        state.phase,
        SessionPhase::Idle,
        "LocalLoadingReset 后 phase 应为 Idle"
    );
    assert!(
        !ACP_STATE.state().read().is_loading,
        "LocalLoadingReset 后 is_loading 应为 false"
    );

    // 幂等：phase 已 Idle 时再次 dispatch 无副作用
    super::dispatch_and_notify(&mut state, &AcpEventData::LocalLoadingReset);
    assert_eq!(state.phase, SessionPhase::Idle, "幂等：phase 保持 Idle");
    assert!(
        !ACP_STATE.state().read().is_loading,
        "幂等：is_loading 保持 false"
    );
}

/// S4.2 回归：取消（LocalLoadingReset）后，服务端正常收尾的 TurnInterrupted
/// 到达不得把 loading 拉回。修复前 cancel_consumer 只直接写 ACP_STATE、
/// bridge phase 仍为 PromptRunning——TurnInterrupted 的 push_acp_state 会
/// 用 phase 重算 is_loading=true（取消后 loading 闪回 + 提交判定竞态）。
#[test]
#[serial]
fn test_loading_reset_then_turn_interrupted_keeps_idle() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();

    let mut state = make_state(SessionPhase::Idle, 1);
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::PromptSubmitted {
            request_id: Some("r1".into()),
        },
    );
    assert!(ACP_STATE.state().read().is_loading);

    // 取消：LocalLoadingReset
    super::dispatch_and_notify(&mut state, &AcpEventData::LocalLoadingReset);
    assert_eq!(state.phase, SessionPhase::Idle);

    // 服务端取消收尾：TurnInterrupted（request_id 配对 → 非 stale）
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TurnInterrupted {
            reason: "user-cancelled".into(),
            request_id: Some("r1".into()),
        },
    );
    assert_eq!(
        state.phase,
        SessionPhase::Idle,
        "取消后 TurnInterrupted 到达：phase 保持 Idle"
    );
    assert!(
        !ACP_STATE.state().read().is_loading,
        "取消后 loading 不得闪回"
    );
}

/// [回归] TurnSuspended 不得丢弃仍在运行的同步 subagent：
/// 归档已产出前缀后保留活动组，后续 SubagentStopped 仍能落到同一容器。
#[test]
#[serial]
fn test_turn_suspended_keeps_running_subagent() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::PromptRunning, 0);
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "sync-1".into(),
            agent_name: "coder".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );
    assert!(state.current_turn.has_running_subagent());

    super::dispatch_and_notify(&mut state, &AcpEventData::TurnSuspended);
    assert!(
        state.current_turn.has_running_subagent(),
        "挂起后运行中的 subagent 必须保留"
    );
    assert_eq!(state.current_turn.subagent_ids(), vec!["sync-1"]);

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStopped {
            agent_id: "sync-1".into(),
            result: "done".into(),
            is_error: false,
        },
    );
    assert!(!state.current_turn.has_running_subagent());
    assert_eq!(state.current_turn.subagent_ids(), vec!["sync-1"]);
}

/// [回归] stale TurnInterrupted 只归档旧 turn 前缀，不重置仍在运行的组。
#[test]
#[serial]
fn test_stale_interrupt_keeps_running_subagent() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::PromptRunning, 0);
    state.turn_generation = 2;
    state.last_prompt_generation = 1;
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "sync-1".into(),
            agent_name: "coder".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TurnInterrupted {
            reason: "stale".into(),
            request_id: None,
        },
    );
    assert!(
        state.current_turn.has_running_subagent(),
        "stale 归档后运行中的 subagent 必须保留"
    );
    assert_eq!(state.current_turn.subagent_ids(), vec!["sync-1"]);
}

/// [回归] 非 stale 取消同样不得重置仍在运行的组，否则 SubagentStopped 丢失。
#[test]
#[serial]
fn test_cancel_interrupt_keeps_running_subagent() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::PromptRunning, 0);
    state.turn_generation = 1;
    state.last_prompt_generation = 1;
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "sync-1".into(),
            agent_name: "coder".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TurnInterrupted {
            reason: "user-cancelled".into(),
            request_id: None,
        },
    );
    assert!(
        state.current_turn.has_running_subagent(),
        "取消归档后运行中的 subagent 必须保留"
    );
    assert_eq!(state.current_turn.subagent_ids(), vec!["sync-1"]);
}

use crate::kit::atoms::{ACP_STATE, BG_AGENT_IDS, VIEW_MODELS, ViewModelsSnapshot};
