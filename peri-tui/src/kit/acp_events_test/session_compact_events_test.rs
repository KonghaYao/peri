//! Compact 生命周期用例（完成提示与 TurnDone 保窗语义）。

use super::AcpEventData;
use super::BridgeState;
use super::CurrentTurn;
use super::FeedbackChannel;
use super::FeedbackLevel;
use super::SessionPhase;
use super::TuiCommandFeedback;
use super::TuiRenderUnit;

use super::serial;

#[test]
#[serial]
fn test_auto_trigger_compact_completed_injects_detailed_system_note() {
    let mut state = BridgeState {
        child_runs: Default::default(),
        variant: 0,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase: SessionPhase::PromptRunning,
        popup_kind: None,
        generation: 0,
        active_session_id: "test-session".to_string(),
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
    };

    super::super::compact::handle_compact_completed(
        &mut state, "", "auto", "micro", 7, 2048, 0, 2, 1,
    );

    let notes: Vec<_> = state
        .current_turn
        .view_models()
        .iter()
        .filter_map(|unit| match unit {
            crate::kit::tui_render_unit::TuiRenderUnit::TuiSystemNote(note) => Some(&note.text),
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 1);
    for expected in ["7", "2048", "2", "1"] {
        assert!(
            notes[0].contains(expected),
            "compact note 缺少 {expected}: {}",
            notes[0]
        );
    }
    assert!(!state.compact_just_completed);
}

#[test]
#[serial]
fn test_async_compact_completed_shows_async_type_and_measured_token_saving() {
    let mut state = BridgeState {
        child_runs: Default::default(),
        variant: 0,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase: SessionPhase::PromptRunning,
        popup_kind: None,
        generation: 0,
        active_session_id: "test-session".to_string(),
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
    };

    super::super::compact::handle_compact_completed(
        &mut state, "", "auto", "async", 7, 2048, 0, 2, 1,
    );

    let note = state
        .current_turn
        .view_models()
        .iter()
        .find_map(|unit| match unit {
            crate::kit::tui_render_unit::TuiRenderUnit::TuiSystemNote(note) => Some(&note.text),
            _ => None,
        })
        .expect("async compact 应注入 system note");
    assert!(
        note.contains("Async compaction"),
        "async 应使用异步压缩类型文案: {note}"
    );
    assert!(
        note.contains("2048"),
        "应展示事件携带的 token 节省量: {note}"
    );
    assert!(note.contains("tokens saved"), "应展示真实节省口径: {note}");
    for forbidden in ["完整压缩", "Full compaction", "unmeasured", "未测量"] {
        assert!(
            !note.contains(forbidden),
            "async 不得显示 {forbidden}: {note}"
        );
    }

    let zh = crate::i18n::LcRegistry::new(Some("zh-CN"));
    assert_eq!(zh.tr("app-note-compact-type-async"), "异步压缩");
    assert_eq!(zh.tr("app-note-compact-type-legacy"), "旧版压缩");
}

#[test]
#[serial]
fn test_full_compact_completed_shows_unmeasured_token_saving() {
    let mut state = BridgeState {
        child_runs: Default::default(),
        variant: 0,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase: SessionPhase::PromptRunning,
        popup_kind: None,
        generation: 0,
        active_session_id: "test-session".to_string(),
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
    };

    super::super::compact::handle_compact_completed(&mut state, "", "auto", "full", 7, 0, 0, 2, 1);

    let note = state
        .current_turn
        .view_models()
        .iter()
        .find_map(|unit| match unit {
            crate::kit::tui_render_unit::TuiRenderUnit::TuiSystemNote(note) => Some(&note.text),
            _ => None,
        })
        .expect("Full compact 应注入 system note");
    assert!(
        note.contains("Full compaction"),
        "旧 full 事件应保持 Full 兼容展示: {note}"
    );
    assert!(note.contains("unmeasured"), "Full 应显示未测量: {note}");
    assert!(
        !note.contains("0 tokens saved"),
        "legacy 0 不得显示为真实节省: {note}"
    );
}

#[test]
#[serial]
fn test_unknown_and_empty_compact_strategy_use_legacy_unmeasured_detail() {
    for strategy in ["unknown", ""] {
        let mut state = BridgeState {
            child_runs: Default::default(),
            variant: 0,
            committed: im::Vector::new(),
            current_turn: CurrentTurn::new(),
            phase: SessionPhase::PromptRunning,
            popup_kind: None,
            generation: 0,
            active_session_id: "test-session".to_string(),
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
        };

        super::super::compact::handle_compact_completed(
            &mut state, "", "auto", strategy, 7, 0, 0, 2, 1,
        );

        let note = state
            .current_turn
            .view_models()
            .iter()
            .find_map(|unit| match unit {
                crate::kit::tui_render_unit::TuiRenderUnit::TuiSystemNote(note) => Some(&note.text),
                _ => None,
            })
            .expect("未知或空策略的 legacy compact 应注入 system note");
        assert!(
            note.contains("Legacy compaction"),
            "strategy={strategy:?} 应使用通用旧策略文案: {note}"
        );
        for forbidden in ["完整压缩", "Full compaction"] {
            assert!(
                !note.contains(forbidden),
                "strategy={strategy:?} 不得伪装为 Full（{forbidden}）: {note}"
            );
        }
        assert!(
            note.contains("unmeasured"),
            "strategy={strategy:?} 应保留未测量模板: {note}"
        );
        assert!(
            !note.contains("0 tokens saved"),
            "strategy={strategy:?} 不得显示 legacy numeric 0: {note}"
        );
    }
}

#[test]
fn test_legacy_full_compact_completed_event_decodes_with_outcome_field() {
    let event: peri_acp_types::event::ExecutorEvent = serde_json::from_value(serde_json::json!({
        "type": "compact_completed",
        "value": {
            "summary": "legacy full summary",
            "messages": [],
            "trigger": "manual",
            "strategy": "full",
            "affected_count": 4,
            "estimated_tokens_saved": 0,
            "files": [],
            "skills": [],
            "outcome": "full_applied"
        }
    }))
    .expect("旧 CompactCompleted 事件应保持可解码");
    match event {
        peri_acp_types::event::ExecutorEvent::CompactCompleted {
            strategy, trigger, ..
        } => {
            assert_eq!(strategy, peri_acp_types::event::CompactStrategy::Full);
            assert_eq!(trigger, peri_acp_types::event::CompactTrigger::Manual);
        }
        other => panic!("应为 CompactCompleted，实际: {other:?}"),
    }
}

/// REQ-C02 / A12: Compact 完成后 TurnDone **不再**触发 session/resume 重放。
///
/// 场景 A：命令 compact（Immediate）后无流事件 → TurnDone 只清标志与桥接 note，
/// 已加载窗口与 Compact 提示原地保留，THREAD_LOAD_TX 保持空闲。
/// 场景 B：agent 内部 Async Compact 后有后续流事件 → 标志被清除，同样不触发。
///
/// 注：THREAD_LOAD_TX 是 OnceLock，两场景合并为单测试以避免 set 冲突；这里保留
/// dispatcher 的装配只为断言「没有任何 load 请求被派发」。
#[tokio::test]
#[serial]
async fn test_compact_turndone_keeps_window_without_reload() {
    use tokio::sync::mpsc;

    // ── 场景 A：命令 compact → 触发 reload ──────────────────────────
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();

    let (client_transport, _server_transport) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, _notification_tx, _notification_rx) =
        crate::acp_client::AcpTuiClient::new(client_transport);
    let (tx_a, mut rx_a) =
        mpsc::unbounded_channel::<crate::kit::thread_load_consumer::ThreadLoadRequest>();
    // THREAD_LOAD_TX 是 OnceLock：set 失败（已被占用）时 sender 不是本用例持有的
    // `tx_a`，下面两条 `rx_a` 空断言会退化成真空（rx 永远为空、怎么都通过）。装配
    // 必须显式确认成功，让「断言不再指向本用例的通道」成为可见失败。
    if THREAD_LOAD_TX
        .set(crate::kit::thread_load_consumer::ThreadLoadDispatcher::new(
            tx_a, client,
        ))
        .is_err()
    {
        panic!("THREAD_LOAD_TX 已被占用：本用例的「不触发 reload」断言会变成真空");
    }

    let mut state = BridgeState {
        child_runs: Default::default(),
        variant: 0,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase: SessionPhase::Idle,
        popup_kind: None,
        generation: 0,
        active_session_id: "test-session".to_string(),
        compact_just_completed: true,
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
    };

    // Phase 5 Step 7 补遗（Step 8 回归修复）：manual compact 场景的 UiOnly
    // CommandFeedback 写入 PENDING_COMPACT_NOTE（跨 replay 存活桥接，
    // 沿袭 aecc2834；replay reset 清空 committed 后由 acp_bridge reset 分支
    // 重建 SystemNote 到 current_turn）。
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CommandFeedback(TuiCommandFeedback {
            level: FeedbackLevel::Info,
            message: "已压缩 2 条消息".into(),
            channel: FeedbackChannel::UiOnly,
        }),
    );
    assert_eq!(
        crate::kit::atoms::PENDING_COMPACT_NOTE
            .state()
            .read()
            .clone(),
        Some("已压缩 2 条消息".to_string()),
        "场景 A: manual compact 的 UiOnly CommandFeedback 应写入 PENDING_COMPACT_NOTE"
    );

    // REQ-C02 / A12: 已加载窗口必须先有一条旧消息——TurnDone 之后它必须还在。
    state.committed.push_back(TuiRenderUnit::TuiUserBubble(
        crate::kit::tui_render_unit::TuiUserBubble::new("compact 之前已加载的旧消息".into()),
    ));

    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);

    assert!(
        rx_a.try_recv().is_err(),
        "场景 A: 手动 Compact 完成后不得再触发 session/resume（REQ-C02）"
    );
    assert!(!state.compact_just_completed, "场景 A: flag 应清除");
    // 已加载窗口保留：旧消息仍在原位，Compact 提示按既有文案落在同一视图里。
    assert_eq!(
        state.committed.len(),
        2,
        "场景 A: 已加载窗口未被整体替换（旧消息 + Compact 提示）"
    );
    assert!(
        matches!(
            &state.committed[0],
            TuiRenderUnit::TuiUserBubble(bubble) if bubble.text.contains("已加载的旧消息")
        ),
        "场景 A: 旧消息仍在窗口首位"
    );
    assert!(
        state.committed.iter().any(|unit| matches!(
            unit,
            TuiRenderUnit::TuiSystemNote(note) if note.text.contains("已压缩 2 条消息")
        )),
        "场景 A: Compact 提示仍落在当前视图"
    );
    assert!(
        crate::kit::atoms::PENDING_COMPACT_NOTE
            .state()
            .read()
            .is_none(),
        "场景 A: 无 replay 可跨，桥接 note 不再残留"
    ); // ── 场景 B：agent 内部 compact → 不触发 reload ──────────────────
    // S4.1 红测试改造：按真实时序（CompactCompleted → 流事件 → TurnDone）
    // 构造，并补 rx 空断言。修复前流事件不清除 compact_just_completed 标志
    // → TurnDone 误发送（rx 非空，测试红）；修复后标志被流事件清除 → rx 空。
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();

    let mut state = BridgeState {
        child_runs: Default::default(),
        variant: 1,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase: SessionPhase::PromptRunning,
        popup_kind: None,
        generation: 0,
        active_session_id: "test-session".to_string(),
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
    };

    // ① CompactCompleted（auto）：不置标志（S4.1 方案 A——服务端透传 trigger，
    //    trigger=auto 不置位，zero-output 后重放旧消息的边缘洞根治）。
    //    同时注入 SystemNote（current_turn 非空）
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactCompleted {
            summary: "compact summary".into(),
            messages: Vec::new(),
            trigger: "auto".into(),
            strategy: "micro".into(),
            affected_count: 2,
            estimated_tokens_saved: 512,
            estimated_tokens_after: 0,
            files: vec![],
            skills: vec![],
        },
    );
    assert!(
        !state.compact_just_completed,
        "场景 B: trigger=auto 后标志不应置位（方案 A）"
    );

    // ② agent 继续产出——流事件到达（标志从未置位，防御逻辑无操作）
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: "agent response after compact".into(),
            message_id: None,
            agent_id: None,
        }),
    );
    assert!(
        !state.compact_just_completed,
        "场景 B: 流事件到达后标志仍不应置位"
    );

    // ③ turn 结束——不得触发 session/resume 重放
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);

    assert!(!state.compact_just_completed, "场景 B: flag 应清除");
    assert!(
        rx_a.try_recv().is_err(),
        "场景 B: THREAD_LOAD_TX 不应收到消息（trigger=auto 不触发重放）"
    );

    // ── 场景 B 补遗（Step 8）：trigger=auto 场景（标志未置位）的 UiOnly
    // CommandFeedback 不得写 PENDING_COMPACT_NOTE——无 replay 触发，避免
    // 残留串到后续 thread 切换的 reset。
    crate::kit::atoms::PENDING_COMPACT_NOTE.set(None);
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CommandFeedback(TuiCommandFeedback {
            level: FeedbackLevel::Info,
            message: "已压缩 2 条消息".into(),
            channel: FeedbackChannel::UiOnly,
        }),
    );
    assert!(
        crate::kit::atoms::PENDING_COMPACT_NOTE
            .state()
            .read()
            .is_none(),
        "场景 B: trigger=auto 的 CommandFeedback 不应写 PENDING_COMPACT_NOTE"
    );

    // ── 场景 B2：manual compact + 流事件（方案 B 防御路径保留）────────
    // manual compact 置位后，若 agent 继续产出流事件（理论上 manual 是
    // Immediate 命令无流事件，但防御逻辑保留），标志被清除，TurnDone
    // 不触发 reload。
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactCompleted {
            summary: "manual compact summary".into(),
            messages: Vec::new(),
            trigger: "manual".into(),
            strategy: "full".into(),
            affected_count: 4,
            estimated_tokens_saved: 1024,
            estimated_tokens_after: 0,
            files: vec![],
            skills: vec![],
        },
    );
    assert!(
        state.compact_just_completed,
        "场景 B2: manual compact 后标志应置位"
    );
    // B2 补充（issue 2026-08-08-e2e-compact-command-screenshot-too-early）：
    // Phase 5 Step 7 文案移交 CommandFeedback 渲染后，SystemNote 注入职责
    // 由 handle_command_feedback 承担（manual 场景写入 PENDING_COMPACT_NOTE
    // 跨 replay 存活——见场景 A/B 补遗断言）；此处仅保留标志链断言。

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: "defensive stream after manual compact".into(),
            message_id: None,
            agent_id: None,
        }),
    );
    assert!(
        !state.compact_just_completed,
        "场景 B2: 流事件到达后标志应清除（方案 B 防御）"
    );

    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(!state.compact_just_completed, "场景 B2: flag 应清除");
    assert!(
        rx_a.try_recv().is_err(),
        "场景 B2: 防御路径下也不应触发重放"
    );
}

use crate::kit::atoms::{THREAD_LOAD_TX, VIEW_MODELS, ViewModelsSnapshot};

fn compact_test_state() -> BridgeState {
    let mut state = super::super::make_fold_test_state();
    state.active_session_id = "test-session".to_string();
    state.phase = SessionPhase::PromptRunning;
    state
}

fn current_note_texts(state: &mut BridgeState) -> Vec<String> {
    state
        .current_turn
        .view_models()
        .iter()
        .filter_map(|unit| match unit {
            TuiRenderUnit::TuiSystemNote(note) => Some(note.text.clone()),
            _ => None,
        })
        .collect()
}

fn all_note_texts(state: &mut BridgeState) -> Vec<String> {
    let mut texts: Vec<String> = state
        .committed
        .iter()
        .filter_map(|unit| match unit {
            TuiRenderUnit::TuiSystemNote(note) => Some(note.text.clone()),
            _ => None,
        })
        .collect();
    texts.extend(current_note_texts(state));
    texts
}

fn published_note_texts() -> Vec<String> {
    fn collect(units: &im::Vector<TuiRenderUnit>, out: &mut Vec<String>) {
        for unit in units {
            match unit {
                TuiRenderUnit::TuiSystemNote(note) => out.push(note.text.clone()),
                TuiRenderUnit::TuiCollapsedGroup(group) => {
                    for inner in &group.view_models {
                        if let TuiRenderUnit::TuiSystemNote(note) = inner {
                            out.push(note.text.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut texts = Vec::new();
    collect(
        &crate::kit::atoms::VIEW_MODELS.state().read().items,
        &mut texts,
    );
    texts
}

/// 顶层可见的 SystemNote 文本（不递归展开 CollapsedGroup）。
fn top_level_note_texts() -> Vec<String> {
    crate::kit::atoms::VIEW_MODELS
        .state()
        .read()
        .items
        .iter()
        .filter_map(|unit| match unit {
            TuiRenderUnit::TuiSystemNote(note) => Some(note.text.clone()),
            _ => None,
        })
        .collect()
}

/// 被折进正文空档折叠组的 SystemNote 文本。
fn grouped_note_texts() -> Vec<String> {
    let mut texts = Vec::new();
    for unit in &crate::kit::atoms::VIEW_MODELS.state().read().items {
        if let TuiRenderUnit::TuiCollapsedGroup(group) = unit {
            for inner in &group.view_models {
                if let TuiRenderUnit::TuiSystemNote(note) = inner {
                    texts.push(note.text.clone());
                }
            }
        }
    }
    texts
}

fn dispatch_tool_round(state: &mut BridgeState, id: &str) {
    super::dispatch_and_notify(
        state,
        &AcpEventData::ToolStarted(crate::kit::stream_data::TuiToolStarted {
            tool_id: id.into(),
            tool_name: "Read".into(),
            input_summary: format!("{id}.rs"),
            raw_input: serde_json::json!({ "path": format!("{id}.rs") }),
            agent_id: None,
            origin_message_id: None,
            origin_readable: None,
        }),
    );
    super::dispatch_and_notify(
        state,
        &AcpEventData::ToolEnded(crate::kit::stream_data::TuiToolEnded {
            images: Vec::new(),
            images_omitted: 0,
            tool_id: id.into(),
            output_summary: "ok".into(),
            is_error: false,
            agent_id: None,
        }),
    );
}

fn dispatch_text(state: &mut BridgeState, text: &str, message_id: &str) {
    super::dispatch_and_notify(
        state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: text.into(),
            message_id: Some(message_id.into()),
            agent_id: None,
        }),
    );
}

fn async_completed(tokens: u64) -> AcpEventData {
    AcpEventData::CompactCompleted {
        summary: String::new(),
        messages: Vec::new(),
        trigger: "auto".into(),
        strategy: "async".into(),
        affected_count: 5,
        estimated_tokens_saved: tokens,
        estimated_tokens_after: 0,
        files: vec![],
        skills: vec![],
    }
}

#[test]
#[serial]
fn test_compact_scheduled_shows_compacting_row_and_completed_replaces_it() {
    let mut state = compact_test_state();
    let compacting = crate::i18n::tr("app-compact-compressing");

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    assert_eq!(current_note_texts(&mut state), vec![compacting.clone()]);

    // 复用同一在途任务的重复事件不得堆叠多行。
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    assert_eq!(current_note_texts(&mut state), vec![compacting.clone()]);

    super::dispatch_and_notify(&mut state, &async_completed(777));
    let notes = current_note_texts(&mut state);
    assert_eq!(notes.len(), 1, "完成应替换压缩中行: {notes:?}");
    assert!(
        !notes[0].contains(&compacting),
        "压缩中行应被移除: {}",
        notes[0]
    );
    assert!(
        notes[0].contains("777"),
        "完成提示应含真实节省估算: {}",
        notes[0]
    );
}

#[test]
#[serial]
fn test_compact_started_keeps_legacy_behavior_without_compacting_row() {
    let mut state = compact_test_state();
    let compacting = crate::i18n::tr("app-compact-compressing");

    // 发布阶段 CompactStarted 不单独注入压缩中行：旧端（只发 CompactStarted）
    // 失败时不产生悬挂状态；缺失调度事件时安全降级为仅显示完成提示。
    super::dispatch_and_notify(&mut state, &AcpEventData::CompactStarted);
    assert!(current_note_texts(&mut state).is_empty());
    assert_eq!(state.phase, SessionPhase::PromptRunning);

    // 正常新链路：调度行已存在时 CompactStarted 不重复注入。
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    super::dispatch_and_notify(&mut state, &AcpEventData::CompactStarted);
    assert_eq!(current_note_texts(&mut state), vec![compacting]);

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactEnded {
            strategy: "async".into(),
            outcome: "failed".into(),
        },
    );
    assert!(current_note_texts(&mut state).is_empty());
}

#[test]
#[serial]
fn test_compact_ended_clears_compacting_row_for_failure_and_cancel() {
    for outcome in ["failed", "interrupted", "deferred"] {
        let mut state = compact_test_state();
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::CompactScheduled {
                strategy: "async".into(),
            },
        );
        assert_eq!(current_note_texts(&mut state).len(), 1);

        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::CompactEnded {
                strategy: "async".into(),
                outcome: outcome.into(),
            },
        );
        assert!(
            current_note_texts(&mut state).is_empty(),
            "outcome={outcome} 应清除压缩中行"
        );

        // 无前置 Scheduled 的终态（事件缺失）也必须安全收敛。
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::CompactEnded {
                strategy: "async".into(),
                outcome: outcome.into(),
            },
        );
        assert!(current_note_texts(&mut state).is_empty());
    }
}

#[test]
#[serial]
fn test_compacting_row_persists_across_turn_and_clears_from_committed() {
    let compacting = crate::i18n::tr("app-compact-compressing");
    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(current_note_texts(&mut state).is_empty());
    assert!(
        state.committed.iter().any(
            |unit| matches!(unit, TuiRenderUnit::TuiSystemNote(note) if note.text == compacting)
        ),
        "TurnDone 应把压缩中行归档进 committed"
    );

    super::dispatch_and_notify(&mut state, &async_completed(1234));
    let notes = all_note_texts(&mut state);
    assert!(
        notes.iter().all(|text| !text.contains(&compacting)),
        "完成应从 committed 清除压缩中行: {notes:?}"
    );
    assert!(
        notes.iter().any(|text| text.contains("1234")),
        "完成提示应落在当前视图: {notes:?}"
    );
}

#[test]
#[serial]
fn test_compacting_row_in_committed_clears_on_failure() {
    let compacting = crate::i18n::tr("app-compact-compressing");
    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(
        all_note_texts(&mut state)
            .iter()
            .any(|text| text.contains(&compacting))
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactEnded {
            strategy: "async".into(),
            outcome: "failed".into(),
        },
    );
    assert!(all_note_texts(&mut state).is_empty());
}

#[test]
#[serial]
fn test_compacting_row_is_removed_with_history_window_enabled() {
    use crate::kit::history_window::{HistoryWindow, HistoryWindowConfig, WindowIdentity};

    let compacting = crate::i18n::tr("app-compact-compressing");
    let mut state = compact_test_state();
    state.window = HistoryWindow::new(HistoryWindowConfig::enabled());
    state
        .window
        .begin_window(WindowIdentity::new("test-session", "gen-1", 1, "snap-1"));
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(
        state.committed.iter().any(
            |unit| matches!(unit, TuiRenderUnit::TuiSystemNote(note) if note.text == compacting)
        )
    );

    super::dispatch_and_notify(&mut state, &async_completed(55));
    assert!(
        state.committed.iter().all(
            |unit| !matches!(unit, TuiRenderUnit::TuiSystemNote(note) if note.text == compacting)
        ),
        "窗口开启时也应移除已归档的压缩中行"
    );
    assert!(
        all_note_texts(&mut state)
            .iter()
            .any(|text| text.contains("55"))
    );
}

#[test]
#[serial]
fn test_rewind_and_agent_failure_clear_compacting_row() {
    let compacting = crate::i18n::tr("app-compact-compressing");

    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::RewindCompleted {
            messages: vec![serde_json::json!({
                "role": "user",
                "id": "m1",
                "content": "kept",
            })],
        },
    );
    assert!(
        all_note_texts(&mut state)
            .iter()
            .all(|text| !text.contains(&compacting)),
        "回退应清除压缩中行"
    );

    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::AgentExecutionFailed {
            message: "provider down".into(),
        },
    );
    let notes = all_note_texts(&mut state);
    assert!(
        notes.iter().all(|text| !text.contains(&compacting)),
        "执行失败应清除压缩中行: {notes:?}"
    );
    assert!(notes.iter().any(|text| text.contains("provider down")));
}

#[test]
#[serial]
fn test_compact_scheduled_row_is_top_level_visible_amid_process_units() {
    let compacting = crate::i18n::tr("app-compact-compressing");
    let mut state = compact_test_state();
    dispatch_text(&mut state, "正文 A", "m1");
    dispatch_tool_round(&mut state, "t1");

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    // 后续过程单元与正文包围提示行：旧实现会把压缩中行折进 CollapsedGroup。
    dispatch_tool_round(&mut state, "t2");
    dispatch_text(&mut state, "正文 B", "m2");

    assert_eq!(
        top_level_note_texts(),
        vec![compacting.clone()],
        "压缩中行必须作为顶层可见行出现"
    );
    assert!(
        !grouped_note_texts().contains(&compacting),
        "压缩中行不得被折进过程折叠组"
    );
    assert!(
        crate::kit::atoms::VIEW_MODELS
            .state()
            .read()
            .items
            .iter()
            .any(|unit| matches!(unit, TuiRenderUnit::TuiSystemNote(note) if note.text == compacting && note.standalone)),
        "压缩中行应携带 standalone 标记"
    );
}

#[test]
#[serial]
fn test_auto_compact_completed_shows_top_level_note_with_async_strategy_and_saved() {
    let compacting = crate::i18n::tr("app-compact-compressing");
    let async_type = crate::i18n::tr("app-note-compact-type-async");
    let mut state = compact_test_state();
    dispatch_text(&mut state, "正文 A", "m1");
    dispatch_tool_round(&mut state, "t1");
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    dispatch_tool_round(&mut state, "t2");
    dispatch_text(&mut state, "正文 B", "m2");

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactCompleted {
            summary: "新摘要".into(),
            messages: Vec::new(),
            trigger: "auto".into(),
            strategy: "async".into(),
            affected_count: 97,
            estimated_tokens_saved: 121_933,
            estimated_tokens_after: 72_780,
            files: Vec::new(),
            skills: Vec::new(),
        },
    );
    dispatch_tool_round(&mut state, "t3");

    let notes = top_level_note_texts();
    assert_eq!(notes.len(), 1, "完成应替换压缩中行: {notes:?}");
    let note = &notes[0];
    assert!(!note.contains(&compacting), "压缩中行应被移除: {note}");
    assert!(
        note.contains(&async_type),
        "auto async 完成应使用异步压缩文案: {note}"
    );
    assert!(
        note.contains("121933"),
        "完成提示应含估算节省 token: {note}"
    );
    assert!(note.contains("97"), "完成提示应含受影响消息数: {note}");
    for forbidden in ["完整压缩", "Full compaction", "unmeasured", "未测量"] {
        assert!(
            !note.contains(forbidden),
            "async 完成提示不得显示 {forbidden}: {note}"
        );
    }
    assert!(
        !grouped_note_texts()
            .iter()
            .any(|text| text.contains(&compacting)),
        "压缩中行不得残留在折叠组中"
    );
    assert!(
        !grouped_note_texts()
            .iter()
            .any(|text| text.contains("121933")),
        "完成提示不得被折进过程折叠组"
    );

    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(
        top_level_note_texts()
            .iter()
            .any(|text| text.contains("121933")),
        "TurnDone 归档后完成提示仍应作为顶层可见行保留"
    );
}

#[test]
#[serial]
fn test_compact_completed_refreshes_context_usage_immediately() {
    use crate::kit::atoms::{CONTEXT_USAGE, ContextUsage};

    let previous = *CONTEXT_USAGE.state().read();
    *CONTEXT_USAGE.state().write() = Some(ContextUsage::Known {
        tokens: 194_713,
        window: 204_800,
    });
    let mut state = compact_test_state();

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactCompleted {
            summary: String::new(),
            messages: Vec::new(),
            trigger: "auto".into(),
            strategy: "async".into(),
            affected_count: 97,
            estimated_tokens_saved: 121_933,
            estimated_tokens_after: 72_780,
            files: Vec::new(),
            skills: Vec::new(),
        },
    );

    assert_eq!(
        *CONTEXT_USAGE.state().read(),
        Some(ContextUsage::Known {
            tokens: 72_780,
            window: 204_800,
        }),
        "CompactCompleted 应立即用压缩后估算刷新上下文占用"
    );
    *CONTEXT_USAGE.state().write() = previous;
}

#[test]
#[serial]
fn test_compacting_note_in_legacy_span_is_hidden_and_allows_next_schedule() {
    use crate::kit::history_paging::{
        close_own_entry, mark_own_entry, note_own_entry_unit, reset_browsing_state,
    };
    use crate::kit::history_window::{HistoryWindow, HistoryWindowConfig};

    reset_browsing_state();
    let compacting = crate::i18n::tr("app-compact-compressing");
    let mut state = compact_test_state();
    state.window = HistoryWindow::new(HistoryWindowConfig::default());
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(
        state.committed.iter().any(
            |unit| matches!(unit, TuiRenderUnit::TuiSystemNote(note) if note.text == compacting)
        )
    );
    // legacy 分页区间覆盖 note 槽位：清理不得跳过它而留下永久提示。
    mark_own_entry("legacy:page", 1);
    note_own_entry_unit(0);
    close_own_entry();

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactEnded {
            strategy: "async".into(),
            outcome: "failed".into(),
        },
    );
    assert!(
        state.committed.iter().all(
            |unit| !matches!(unit, TuiRenderUnit::TuiSystemNote(note) if note.text == compacting)
        ),
        "旧区间内的压缩中行必须被隐藏"
    );
    assert!(
        published_note_texts().is_empty(),
        "展示快照不得包含已清除的压缩中行: {:?}",
        published_note_texts()
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    assert_eq!(current_note_texts(&mut state), vec![compacting.clone()]);
    assert_eq!(
        published_note_texts(),
        vec![compacting.clone()],
        "隐藏哨兵不得抑制后续压缩提示"
    );
    assert_eq!(
        top_level_note_texts(),
        vec![compacting.clone()],
        "隐藏哨兵之后的新压缩中行必须顶层可见"
    );
    state.inject_system_note(
        "普通通知".into(),
        crate::kit::tui_render_unit::TuiNoteLevel::Info,
    );
    let notes = published_note_texts();
    assert!(
        notes.iter().any(|text| text == "普通通知"),
        "隐藏哨兵不得误隐藏正常行: {notes:?}"
    );
    assert!(
        notes.iter().all(|text| !text.is_empty()),
        "隐藏哨兵不得作为空行发布: {notes:?}"
    );
    reset_browsing_state();
}

#[test]
#[serial]
fn test_compacting_note_in_mapped_window_slot_is_hidden_and_allows_next_schedule() {
    use crate::kit::history_window::{
        HistoryWindow, HistoryWindowConfig, PersistentEntryKey, WindowIdentity,
    };

    let compacting = crate::i18n::tr("app-compact-compressing");
    let mut state = compact_test_state();
    state.window = HistoryWindow::new(HistoryWindowConfig::enabled());
    state
        .window
        .begin_window(WindowIdentity::new("test-session", "gen-1", 1, "snap-1"));
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    let key = PersistentEntryKey::own("test-session:mapped");
    assert!(
        state.window.mark_existing_display_slot(key, 0, 1),
        "测试夹具须占用 note 所在槽位"
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactEnded {
            strategy: "async".into(),
            outcome: "failed".into(),
        },
    );
    assert!(
        state.committed.iter().all(
            |unit| !matches!(unit, TuiRenderUnit::TuiSystemNote(note) if note.text == compacting)
        ),
        "已映射槽位内的压缩中行必须被隐藏"
    );
    assert!(
        published_note_texts().is_empty(),
        "展示快照不得包含已清除的压缩中行: {:?}",
        published_note_texts()
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    assert_eq!(current_note_texts(&mut state), vec![compacting.clone()]);
    assert_eq!(
        published_note_texts(),
        vec![compacting],
        "隐藏哨兵不得抑制后续压缩提示"
    );
}

#[test]
#[serial]
fn test_compacting_row_does_not_block_zero_output_rollback() {
    if let Some(mu) = crate::kit::atoms::INPUT_RESTORE_TEXT.get() {
        mu.lock().take();
    }
    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::LocalUserBubble {
            text: "A".into(),
            attachments: Vec::new(),
        },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::PromptSubmitted { request_id: None },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TurnInterrupted {
            reason: "user cancelled".into(),
            request_id: None,
        },
    );
    assert!(
        state.committed.is_empty(),
        "压缩中行不应阻止零产出回滚移除用户气泡"
    );
    assert_eq!(
        crate::kit::atoms::INPUT_RESTORE_TEXT
            .get()
            .and_then(|mu| mu.lock().clone())
            .as_deref(),
        Some("A"),
        "压缩中行不应阻止恢复提交文本"
    );
    // 普通取消不拥有后台摘要任务：压缩中行仍保留。
    assert_eq!(
        current_note_texts(&mut state),
        vec![crate::i18n::tr("app-compact-compressing")]
    );
}

#[test]
#[serial]
fn test_compact_notes_follow_ui_locale() {
    use crate::kit::atoms::{CONTEXT_USAGE, ContextUsage};

    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::i18n::init(Some("en"));
            *CONTEXT_USAGE.state().write() = None;
        }
    }
    let _restore = Restore;

    let event = |strategy: &str| AcpEventData::CompactCompleted {
        summary: String::new(),
        messages: Vec::new(),
        trigger: "auto".into(),
        strategy: strategy.into(),
        affected_count: 141,
        estimated_tokens_saved: 118_869,
        estimated_tokens_after: 68_859,
        files: Vec::new(),
        skills: Vec::new(),
    };

    crate::i18n::init(Some("zh-CN"));
    *CONTEXT_USAGE.state().write() = Some(ContextUsage::Known {
        tokens: 184_000,
        window: 200_000,
    });
    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    assert_eq!(current_note_texts(&mut state), vec!["压缩上下文…"]);

    super::dispatch_and_notify(&mut state, &event("async"));
    let zh_notes = current_note_texts(&mut state);
    assert_eq!(zh_notes.len(), 1, "中文完成提示应替换压缩中行");
    let zh = &zh_notes[0];
    assert!(zh.contains("异步压缩完成"), "中文完成提示需本地化: {zh}");
    assert!(
        zh.contains("估算节省 118869 tokens"),
        "应展示估算节省口径: {zh}"
    );
    assert!(
        zh.contains("上下文占用 94% → 34%"),
        "应展示真实占用变化（事件 before = after + saved）: {zh}"
    );
    assert!(
        zh.contains("重新注入 0 个文件、0 个技能）"),
        "Skills 需本地化: {zh}"
    );
    assert!(
        !zh.contains("Async compaction") && !zh.contains("Compressing") && !zh.contains("Skills"),
        "中文界面不得混入英文压缩文案: {zh}"
    );

    crate::i18n::init(Some("en"));
    *CONTEXT_USAGE.state().write() = Some(ContextUsage::Known {
        tokens: 184_000,
        window: 200_000,
    });
    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactScheduled {
            strategy: "async".into(),
        },
    );
    assert_eq!(current_note_texts(&mut state), vec!["Compressing context…"]);

    super::dispatch_and_notify(&mut state, &event("async"));
    let en_notes = current_note_texts(&mut state);
    assert_eq!(en_notes.len(), 1, "英文完成提示应替换压缩中行");
    let en = &en_notes[0];
    assert!(en.contains("Async compaction completed"), "{en}");
    assert!(en.contains("~118869 tokens saved (est.)"), "{en}");
    assert!(en.contains("context 94% → 34%"), "{en}");
    assert!(!en.contains("压缩"), "英文界面不得混入中文压缩文案: {en}");
}

#[test]
#[serial]
fn test_compact_completed_usage_transition_prefers_event_estimates_over_stale_bar() {
    use crate::kit::atoms::{CONTEXT_USAGE, ContextUsage};

    struct Restore(Option<ContextUsage>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::i18n::init(Some("en"));
            *CONTEXT_USAGE.state().write() = self.0;
        }
    }
    let _restore = Restore(*CONTEXT_USAGE.state().read());
    crate::i18n::init(Some("zh-CN"));

    // 状态栏仍是上一次快照 64%（20480/32000）；本次事件 before=29718、after=29679、saved=39。
    *CONTEXT_USAGE.state().write() = Some(ContextUsage::Known {
        tokens: 20_480,
        window: 32_000,
    });
    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactCompleted {
            summary: "This session continues from a previous conversation. Below is the original summary."
                .into(),
            messages: Vec::new(),
            trigger: "auto".into(),
            strategy: "async".into(),
            affected_count: 2,
            estimated_tokens_saved: 39,
            estimated_tokens_after: 29_679,
            files: Vec::new(),
            skills: Vec::new(),
        },
    );

    let note = current_note_texts(&mut state)
        .into_iter()
        .next()
        .expect("完成提示应出现");
    assert!(
        note.contains("上下文占用 93% → 93%"),
        "压缩前百分比应取事件估算而非陈旧状态栏快照: {note}"
    );
    assert!(!note.contains("64%"), "不得展示陈旧快照百分比: {note}");
    assert!(
        !note.contains("This session") && !note.contains("Below") && !note.contains("——"),
        "完成提示不得拼接原始英文摘要正文: {note}"
    );
    assert!(
        note.ends_with("重新注入 0 个文件、0 个技能）"),
        "完成提示需完整本地化且不被截断: {note}"
    );
    assert_eq!(
        *CONTEXT_USAGE.state().read(),
        Some(ContextUsage::Known {
            tokens: 29_679,
            window: 32_000,
        }),
        "压缩完成时状态栏应立即刷新到压缩后估算"
    );
}

#[test]
#[serial]
fn test_compact_completed_legacy_event_falls_back_to_context_usage() {
    use crate::kit::atoms::{CONTEXT_USAGE, ContextUsage};

    struct Restore(Option<ContextUsage>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::i18n::init(Some("en"));
            *CONTEXT_USAGE.state().write() = self.0;
        }
    }
    let _restore = Restore(*CONTEXT_USAGE.state().read());
    crate::i18n::init(Some("zh-CN"));

    *CONTEXT_USAGE.state().write() = Some(ContextUsage::Known {
        tokens: 20_000,
        window: 32_000,
    });
    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactCompleted {
            summary: String::new(),
            messages: Vec::new(),
            trigger: "auto".into(),
            strategy: "async".into(),
            affected_count: 2,
            estimated_tokens_saved: 2_000,
            estimated_tokens_after: 0,
            files: Vec::new(),
            skills: Vec::new(),
        },
    );

    let note = current_note_texts(&mut state)
        .into_iter()
        .next()
        .expect("完成提示应出现");
    assert!(
        note.contains("上下文占用 63% → 56%"),
        "旧事件缺 estimated_tokens_after 时回退状态栏快照扣减: {note}"
    );
    assert_eq!(
        *CONTEXT_USAGE.state().read(),
        Some(ContextUsage::Known {
            tokens: 18_000,
            window: 32_000,
        }),
        "旧事件仍按节省量刷新状态栏占用"
    );
}

#[test]
#[serial]
fn test_compact_completed_omits_percentage_when_usage_unknown() {
    use crate::kit::atoms::{CONTEXT_USAGE, ContextUsage};

    struct Restore(Option<ContextUsage>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::i18n::init(Some("en"));
            *CONTEXT_USAGE.state().write() = self.0;
        }
    }
    let _restore = Restore(*CONTEXT_USAGE.state().read());
    crate::i18n::init(Some("en"));

    for stored in [
        None,
        Some(ContextUsage::Unknown),
        Some(ContextUsage::Known {
            tokens: 1_000,
            window: 0,
        }),
    ] {
        *CONTEXT_USAGE.state().write() = stored;
        let mut state = compact_test_state();
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::CompactCompleted {
                summary: String::new(),
                messages: Vec::new(),
                trigger: "auto".into(),
                strategy: "async".into(),
                affected_count: 5,
                estimated_tokens_saved: 500,
                estimated_tokens_after: 300,
                files: Vec::new(),
                skills: Vec::new(),
            },
        );
        let note = current_note_texts(&mut state)
            .into_iter()
            .next()
            .expect("完成提示应出现");
        assert!(!note.contains('%'), "未知占用不得伪造百分比: {note}");
        assert!(!note.contains("→"), "未知占用不得显示变化箭头: {note}");
        assert_eq!(
            *CONTEXT_USAGE.state().read(),
            stored,
            "窗口未知时不得改写状态栏占用"
        );
    }
}

#[test]
#[serial]
fn test_full_compact_does_not_invent_percentage_without_update() {
    use crate::kit::atoms::{CONTEXT_USAGE, ContextUsage};

    let previous = *CONTEXT_USAGE.state().read();
    struct Restore(Option<ContextUsage>);
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::i18n::init(Some("en"));
            *CONTEXT_USAGE.state().write() = self.0;
        }
    }
    let _restore = Restore(previous);
    crate::i18n::init(Some("en"));
    *CONTEXT_USAGE.state().write() = Some(ContextUsage::Known {
        tokens: 184_000,
        window: 200_000,
    });

    let mut state = compact_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::CompactCompleted {
            summary: String::new(),
            messages: Vec::new(),
            trigger: "auto".into(),
            strategy: "full".into(),
            affected_count: 7,
            estimated_tokens_saved: 0,
            estimated_tokens_after: 0,
            files: Vec::new(),
            skills: Vec::new(),
        },
    );
    let note = current_note_texts(&mut state)
        .into_iter()
        .next()
        .expect("Full 完成提示应出现");
    assert!(note.contains("Full compaction completed"), "{note}");
    assert!(note.contains("unmeasured"), "{note}");
    assert!(
        !note.contains('%'),
        "占用未因事件更新时不得显示百分比变化: {note}"
    );
    assert_eq!(
        *CONTEXT_USAGE.state().read(),
        Some(ContextUsage::Known {
            tokens: 184_000,
            window: 200_000,
        }),
        "未测量的 Full 事件不得改写已知占用"
    );
}
