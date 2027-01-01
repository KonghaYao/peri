//! 正文空档分组回归——正文段落之间连续的过程单元（工具 / thinking / 通知等）
//! 合成一张折叠组，一组一行；点击展开整组，组内不再逐项折叠。
//!
//! 这里从 ACP 事件驱动 `push_view_models` 的完整装配路径，断言快照槽位、
//! 组身份、流式追加入组与冷重建一致性。

use super::AcpEventData;
use super::FoldKey;
use super::FoldState;
use super::TuiReasoningChunk;
use super::TuiRenderUnit;
use super::TuiTextChunk;
use super::TuiToolEnded;
use super::TuiToolStarted;
use super::serial;

use crate::kit::atoms::{VIEW_MODELS, ViewModelsSnapshot};
use crate::kit::tui_render_unit::{TuiCollapsedGroup, TuiNoteLevel};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn text(t: &str, id: &str) -> AcpEventData {
    AcpEventData::TextChunk(TuiTextChunk {
        text: t.into(),
        message_id: Some(id.into()),
        agent_id: None,
    })
}

fn reasoning(t: &str, id: &str) -> AcpEventData {
    AcpEventData::ReasoningChunk(TuiReasoningChunk {
        text: t.into(),
        message_id: Some(id.into()),
        agent_id: None,
    })
}

fn tool_started(id: &str) -> AcpEventData {
    AcpEventData::ToolStarted(TuiToolStarted {
        tool_id: id.into(),
        tool_name: "Read".into(),
        input_summary: format!("{id}.rs"),
        raw_input: serde_json::json!({ "path": format!("{id}.rs") }),
        agent_id: None,
        origin_message_id: None,
        origin_readable: None,
    })
}

fn tool_ended(id: &str) -> AcpEventData {
    AcpEventData::ToolEnded(TuiToolEnded {
        images: Vec::new(),
        images_omitted: 0,
        tool_id: id.into(),
        output_summary: "ok".into(),
        is_error: false,
        agent_id: None,
    })
}

fn dispatch_all(state: &mut super::BridgeState, events: &[AcpEventData]) {
    for event in events {
        super::dispatch_and_notify(state, event);
    }
}

fn current_snapshot() -> ViewModelsSnapshot {
    VIEW_MODELS.state().read().clone()
}

fn body_text(vm: &TuiRenderUnit) -> Option<&str> {
    match vm {
        TuiRenderUnit::TuiAssistantBubble(bubble) => Some(&bubble.text),
        _ => None,
    }
}

fn group_at(snapshot: &ViewModelsSnapshot, idx: usize) -> &TuiCollapsedGroup {
    match &snapshot.items[idx] {
        TuiRenderUnit::TuiCollapsedGroup(group) => group,
        other => panic!("expected TuiCollapsedGroup at [{idx}], got {other:?}"),
    }
}

fn prompt_state() -> super::BridgeState {
    let mut state = super::make_fold_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::PromptSubmitted {
            request_id: Some("r1".into()),
        },
    );
    state
}

/// 正文 A + 3 个过程项（工具 / thinking / 工具）+ 正文 B → 两个正文段 + 一张
/// 折叠组；组行只有一行，展开后组内 3 项原样可见。
#[test]
#[serial]
fn test_body_gap_groups_tools_and_thinking_between_paragraphs() {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[
            text("正文 A", "m1"),
            tool_started("t1"),
            tool_ended("t1"),
            reasoning("先读一下再回答", "m2"),
            tool_started("t2"),
            tool_ended("t2"),
            text("正文 B", "m3"),
        ],
    );
    let snapshot = current_snapshot();
    assert_eq!(
        snapshot.items.len(),
        3,
        "正文 A + 过程区 + 正文 B 应合成 3 个槽位，实际 {:?}",
        snapshot.items
    );
    assert_eq!(body_text(&snapshot.items[0]), Some("正文 A"));
    assert_eq!(body_text(&snapshot.items[2]), Some("正文 B"));

    let group = group_at(&snapshot, 1);
    assert_eq!(group.count, 3, "组内 3 个过程单元");
    assert_eq!(group.fold, FoldState::Collapsed, "组默认折叠为一行");
    assert_eq!(group.key, "tool:t1", "组身份取首个成员的工具身份");
    assert!(
        group
            .view_models
            .iter()
            .any(|vm| matches!(vm, TuiRenderUnit::TuiAssistantBubble(b) if b.reasoning.is_some())),
        "thinking 必须进组"
    );

    // 组行 = 一行；展开后组内 3 项按原样显示。
    let grid = crate::kit::message_area::grid::GridSpec::grid_for(120);
    let collapsed_lines = crate::kit::message_area::render::vm_to_lines(&snapshot.items[1], &grid);
    assert_eq!(collapsed_lines.len(), 1, "折叠组只显示一行摘要");

    crate::kit::fold_overrides::insert(FoldKey::Group(group.key.clone()), FoldState::Expanded);
    crate::kit::acp_events::push_view_models(&mut state);
    let expanded = current_snapshot();
    let expanded_group = group_at(&expanded, 1);
    assert_eq!(expanded_group.fold, FoldState::Expanded);
    let expanded_lines = crate::kit::message_area::render::vm_to_lines(&expanded.items[1], &grid);
    assert_eq!(
        expanded_lines.len(),
        4,
        "组头一行 + 3 个成员各保留自身单行折叠，实际 {:?}",
        expanded_lines
            .iter()
            .map(|line| line
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>())
            .collect::<Vec<_>>()
    );
    assert!(
        expanded_lines
            .iter()
            .any(|line| { line.spans.iter().any(|span| span.content.contains("t1.rs")) }),
        "展开后工具标题摘要可见"
    );
    for member in &expanded_group.view_models {
        let fold = match member {
            TuiRenderUnit::TuiToolCard(card) => card.fold,
            TuiRenderUnit::TuiAssistantBubble(bubble) => {
                bubble.reasoning.as_ref().expect("reasoning member").fold
            }
            other => panic!("unexpected group member {other:?}"),
        };
        assert_eq!(
            fold,
            FoldState::Collapsed,
            "展开组不强制展开成员（保留折叠 pass 的单行折叠）"
        );
    }
}

/// 成员覆盖：单独展开组内成员后重建，只有该成员展开；组摘要/失败计数不变。
#[test]
#[serial]
fn test_member_fold_override_survives_rebuild_without_touching_group() {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[text("正文 A", "m1"), tool_started("t1"), tool_ended("t1")],
    );
    dispatch_all(
        &mut state,
        &[
            tool_started("t2"),
            tool_ended("t2"),
            reasoning("想一想", "m2"),
            text("正文 B", "m3"),
        ],
    );
    let snapshot = current_snapshot();
    let group = group_at(&snapshot, 1);
    assert_eq!(group.count, 3);
    assert_eq!(group.failed_count, 0);
    let title = group.title.clone();
    let key = group.key.clone();

    crate::kit::fold_overrides::insert(FoldKey::Tool("t2".into()), FoldState::Expanded);
    crate::kit::acp_events::push_view_models(&mut state);
    let rebuilt = current_snapshot();
    let group = group_at(&rebuilt, 1);
    assert_eq!(
        group.fold,
        FoldState::Collapsed,
        "组自身折叠态不受成员覆盖影响"
    );
    assert_eq!(group.key, key, "组身份稳定");
    assert_eq!(group.title, title, "组摘要不被成员折叠变化改写");
    assert_eq!(group.count, 3);
    assert_eq!(group.failed_count, 0);
    let folds: Vec<FoldState> = group
        .view_models
        .iter()
        .map(|member| match member {
            TuiRenderUnit::TuiToolCard(card) => card.fold,
            TuiRenderUnit::TuiAssistantBubble(bubble) => {
                bubble.reasoning.as_ref().expect("reasoning member").fold
            }
            other => panic!("unexpected group member {other:?}"),
        })
        .collect();
    assert_eq!(
        folds,
        vec![
            FoldState::Collapsed,
            FoldState::Expanded,
            FoldState::Collapsed
        ],
        "只有被点开的成员展开，其他成员保持默认折叠"
    );
}

/// 相邻正文之间没有过程单元 → 只插入一条回复分隔线，不产生组。
#[test]
#[serial]
fn test_adjacent_paragraphs_without_process_units_have_no_group() {
    let mut state = prompt_state();
    dispatch_all(&mut state, &[text("第一段", "m1"), text("第二段", "m2")]);
    let snapshot = current_snapshot();
    assert_eq!(snapshot.items.len(), 3);
    assert!(matches!(
        &snapshot.items[1],
        TuiRenderUnit::TuiDivider(divider) if divider.label.is_none() && divider.content_hash == 0
    ));
    assert!(
        snapshot
            .items
            .iter()
            .all(|vm| !matches!(vm, TuiRenderUnit::TuiCollapsedGroup(_))),
        "相邻正文无过程单元时不得出组"
    );
}

/// 末尾正文之后的过程单元同样归入末尾组，默认一行。
#[test]
#[serial]
fn test_trailing_process_units_form_tail_group() {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[
            text("回答", "m1"),
            tool_started("t1"),
            tool_ended("t1"),
            tool_started("t2"),
            tool_ended("t2"),
        ],
    );
    let snapshot = current_snapshot();
    assert_eq!(snapshot.items.len(), 2);
    assert_eq!(body_text(&snapshot.items[0]), Some("回答"));
    let group = group_at(&snapshot, 1);
    assert_eq!(group.count, 2);
    assert_eq!(group.fold, FoldState::Collapsed);
    assert_eq!(group.key, "tool:t1");
}

/// 纯 reasoning 的尾气泡不得被 todo 摘要切成第二组。
///
/// todo 插入时只把「含正文的 assistant bubble」当最终回答；纯 reasoning 是过程
/// 单元，若被当成最终回答，todo 会插到它前面，把末尾过程段切成两段并留下一条
/// 单独的 `▸ Thought`。
#[test]
#[serial]
fn test_todo_summary_does_not_split_trailing_reasoning_group() {
    let mut state = prompt_state();
    *crate::kit::atoms::TODO_ITEMS.state().write() = vec![crate::kit::message_area::TodoItem {
        status: crate::kit::message_area::TodoStatus::InProgress,
        content: "处理中".into(),
    }];
    dispatch_all(
        &mut state,
        &[
            tool_started("t1"),
            tool_ended("t1"),
            reasoning("思考", "m2"),
        ],
    );
    let snapshot = current_snapshot();
    assert_eq!(snapshot.items.len(), 2, "items={:?}", snapshot.items);
    let group = group_at(&snapshot, 0);
    assert_eq!(group.count, 2, "工具与 trailing reasoning 应在同一组");
    assert!(
        group.title.contains("Thought"),
        "组标题应包含 Thought，实际 {:?}",
        group.title
    );
    assert!(
        matches!(&snapshot.items[1], TuiRenderUnit::TuiTodoSummary(_)),
        "todo 摘要应在折叠组之后，实际 {:?}",
        snapshot.items
    );
    crate::kit::atoms::TODO_ITEMS.state().write().clear();
}

/// 流式追加：同一空档内的新过程项进入既有组，组身份与用户展开选择保持稳定。
#[test]
#[serial]
fn test_streaming_append_joins_same_group_and_keeps_key() {
    let mut state = prompt_state();
    dispatch_all(&mut state, &[text("开始", "m1"), tool_started("t1")]);
    let first = current_snapshot();
    assert_eq!(first.items.len(), 2, "items={:?}", first.items);
    let first_group = group_at(&first, 1);
    assert_eq!(first_group.count, 1);
    let key = first_group.key.clone();
    let first_hash = first_group.content_hash;

    dispatch_all(&mut state, &[tool_started("t2")]);
    let second = current_snapshot();
    assert_eq!(second.items.len(), 2, "追加过程项不得新建组槽位");
    let second_group = group_at(&second, 1);
    assert_eq!(second_group.count, 2, "新项进入同一组");
    assert_eq!(second_group.key, key, "组身份跨流式追加稳定");
    assert_ne!(
        second_group.content_hash, first_hash,
        "组成员变化必须改变内容哈希（渲染缓存失效）"
    );

    // 用户展开该组后继续追加：覆盖键不变，展开态保持。
    crate::kit::fold_overrides::insert(FoldKey::Group(key.clone()), FoldState::Expanded);
    crate::kit::acp_events::push_view_models(&mut state);
    dispatch_all(&mut state, &[tool_started("t3")]);
    let third = current_snapshot();
    let third_group = group_at(&third, 1);
    assert_eq!(third_group.count, 3);
    assert_eq!(third_group.key, key);
    assert_eq!(
        third_group.fold,
        FoldState::Expanded,
        "同一组的展开覆盖在流式追加后仍生效"
    );
}

/// 通知类单元（system note）与工具同属过程区，进入同一组。
#[test]
#[serial]
fn test_system_note_between_tools_is_grouped() {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[text("正文 A", "m1"), tool_started("t1"), tool_ended("t1")],
    );
    state.inject_system_note("通知：模型已切换".into(), TuiNoteLevel::Info);
    dispatch_all(
        &mut state,
        &[tool_started("t2"), tool_ended("t2"), text("正文 B", "m2")],
    );
    let snapshot = current_snapshot();
    assert_eq!(snapshot.items.len(), 3);
    let group = group_at(&snapshot, 1);
    assert_eq!(group.count, 3, "工具 + 通知 + 工具同组");
    assert!(
        group
            .view_models
            .iter()
            .any(|vm| matches!(vm, TuiRenderUnit::TuiSystemNote(_))),
        "通知必须包含在组内"
    );
}

/// 详情目标（超大正文占位 note / 外置正文工具卡）必须保持独立槽位：
/// 组行只暴露一个槽位，藏进组内的多个详情目标无法分别打开。
#[test]
#[serial]
fn test_detail_target_note_stays_visible_instead_of_grouped() {
    use crate::kit::history_window::{DetailDescriptor, HistoryDetailTarget, HistorySource};

    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[text("正文 A", "m1"), tool_started("t1"), tool_ended("t1")],
    );
    state.inject_system_note(
        "超大内容 · 8.0 KiB · 按需加载详情".into(),
        TuiNoteLevel::Info,
    );
    dispatch_all(
        &mut state,
        &[tool_started("t2"), tool_ended("t2"), text("正文 B", "m2")],
    );
    let note_hash = current_snapshot()
        .items
        .iter()
        .find_map(|vm| match vm {
            TuiRenderUnit::TuiCollapsedGroup(group) => {
                group.view_models.iter().find_map(|vm| match vm {
                    TuiRenderUnit::TuiSystemNote(note) => Some(note.content_hash),
                    _ => None,
                })
            }
            _ => None,
        })
        .expect("占位 note 在注册详情目标前应位于组内");

    crate::kit::atoms::HISTORY_DETAIL_TARGETS.set(vec![HistoryDetailTarget {
        content_hash: note_hash,
        descriptor: DetailDescriptor::new(
            HistorySource::Own,
            "s1:m1",
            8192,
            4096,
            "snap-1",
            "ticket-1",
        ),
    }]);
    crate::kit::acp_events::push_view_models(&mut state);
    let snapshot = current_snapshot();
    assert_eq!(
        snapshot.items.len(),
        5,
        "正文 A + 组(1) + 占位 note + 组(1) + 正文 B，实际 {:?}",
        snapshot.items
    );
    assert_eq!(group_at(&snapshot, 1).count, 1);
    assert!(
        matches!(&snapshot.items[2], TuiRenderUnit::TuiSystemNote(note) if note.content_hash == note_hash),
        "详情目标占位 note 必须独立可见"
    );
    assert_eq!(group_at(&snapshot, 3).count, 1);
    assert_eq!(body_text(&snapshot.items[4]), Some("正文 B"));

    crate::kit::atoms::HISTORY_DETAIL_TARGETS.set(Vec::new());
    crate::kit::acp_events::render::reset_body_gap_group_cache();
}

/// 冷重建一致：清空分组缓存后重新装配，快照逐条结构相等（组身份与成员不变）。
#[test]
#[serial]
fn test_group_snapshot_matches_cold_rebuild() {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[
            text("正文 A", "m1"),
            tool_started("t1"),
            tool_ended("t1"),
            reasoning("想一想", "m2"),
            tool_started("t2"),
            tool_ended("t2"),
            text("正文 B", "m3"),
        ],
    );
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    let hot = current_snapshot();

    crate::kit::acp_events::render::reset_body_gap_group_cache();
    crate::kit::fold_overrides::clear();
    crate::kit::acp_events::push_view_models(&mut state);
    let cold = current_snapshot();

    assert_eq!(hot.items, cold.items, "冷重建必须与热缓存逐条一致");
    assert_eq!(group_at(&hot, 1).key, group_at(&cold, 1).key);
    assert_eq!(group_at(&cold, 1).count, 3);
}

// ---------------------------------------------------------------------------
// 尾部工作组标记（Working shimmer 的判定层）
// ---------------------------------------------------------------------------

fn group_indexes(snapshot: &ViewModelsSnapshot) -> Vec<usize> {
    snapshot
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, vm)| matches!(vm, TuiRenderUnit::TuiCollapsedGroup(_)).then_some(idx))
        .collect()
}

fn changed_from() -> usize {
    crate::kit::atoms::TRANSCRIPT_PUBLICATION.get().changed_from
}

/// 只有「turn 运行中 + 最后一台折叠组」带标记；正文开始流式后旧组立即清除，
/// 且 `changed_from` 覆盖旧组下标（否则缓存保留最后一帧扫光）。
#[test]
#[serial]
fn test_only_tail_group_is_working_and_old_group_is_cleared() {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[
            text("正文 A", "m1"),
            tool_started("t1"),
            tool_ended("t1"),
            text("正文 B", "m2"),
            tool_started("t2"),
            tool_ended("t2"),
        ],
    );
    let snapshot = current_snapshot();
    let groups = group_indexes(&snapshot);
    assert_eq!(
        groups,
        vec![1, 3],
        "两个正文段之间各一台组：{:?}",
        snapshot.items
    );
    assert!(!group_at(&snapshot, 1).is_working, "前一台组不是尾组");
    assert!(group_at(&snapshot, 3).is_working, "尾组在 turn 运行中");

    // 正文 C 开始流式：旧尾组被挤下去。
    let old_index = 3;
    dispatch_all(&mut state, &[text("正文 C", "m3")]);
    let snapshot = current_snapshot();
    assert!(
        !group_at(&snapshot, old_index).is_working,
        "旧尾组必须失去标记"
    );
    assert!(
        changed_from() <= old_index,
        "旧组下标必须落在重扫区间内：changed_from={} old={old_index}",
        changed_from()
    );
}

/// 尾部是 todo 摘要时，跳过它仍点亮前一张组；正文开始流式后同样要清除标记
/// （缓存前缀尾部是 todo，清扫不能只看 `changed_from - 1`）。
#[test]
#[serial]
fn test_todo_summary_at_tail_does_not_hide_working_group() {
    let mut state = prompt_state();
    *crate::kit::atoms::TODO_ITEMS.state().write() = vec![crate::kit::message_area::TodoItem {
        status: crate::kit::message_area::TodoStatus::InProgress,
        content: "Running tests".into(),
    }];
    dispatch_all(
        &mut state,
        &[text("正文 A", "m1"), tool_started("t1"), tool_ended("t1")],
    );
    let snapshot = current_snapshot();
    assert_eq!(snapshot.items.len(), 3, "{:?}", snapshot.items);
    assert!(
        matches!(&snapshot.items[2], TuiRenderUnit::TuiTodoSummary(_)),
        "todo 摘要位于 turn 底部"
    );
    assert!(group_at(&snapshot, 1).is_working, "todo 不遮挡尾组");

    dispatch_all(&mut state, &[text("正文 B", "m2")]);
    let snapshot = current_snapshot();
    assert!(
        !group_at(&snapshot, 1).is_working,
        "旧组被正文挤下去后必须清除（即使前缀尾部是 todo）"
    );
    assert!(
        changed_from() <= 1,
        "旧的 working 组必须重新进入重扫区间：changed_from={}",
        changed_from()
    );
    *crate::kit::atoms::TODO_ITEMS.state().write() = Vec::new();
}

/// turn 结束后标记清除；下一轮只有新的尾组亮起。
#[test]
#[serial]
fn test_turn_done_clears_working_and_next_turn_marks_its_own_tail() {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[text("正文 A", "m1"), tool_started("t1"), tool_ended("t1")],
    );
    assert!(group_at(&current_snapshot(), 1).is_working);

    dispatch_all(&mut state, &[AcpEventData::TurnDone]);
    let snapshot = current_snapshot();
    assert!(
        !group_at(&snapshot, 1).is_working,
        "TurnDone 归档后历史组不得继续亮"
    );

    dispatch_all(
        &mut state,
        &[
            AcpEventData::PromptSubmitted {
                request_id: Some("r2".into()),
            },
            text("正文 C", "m3"),
            tool_started("t2"),
            tool_ended("t2"),
        ],
    );
    let snapshot = current_snapshot();
    let groups = group_indexes(&snapshot);
    assert_eq!(groups.len(), 2, "{:?}", snapshot.items);
    assert!(
        !group_at(&snapshot, groups[0]).is_working,
        "上一轮组保持静态"
    );
    assert!(
        group_at(&snapshot, groups[1]).is_working,
        "本轮尾组才是工作组"
    );
}

/// 中断后（phase == Idle）标记立即清除。
#[test]
#[serial]
fn test_turn_interrupted_clears_working() {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[text("正文 A", "m1"), tool_started("t1"), tool_ended("t1")],
    );
    assert!(group_at(&current_snapshot(), 1).is_working);

    dispatch_all(
        &mut state,
        &[AcpEventData::TurnInterrupted {
            reason: "cancel".into(),
            request_id: None,
        }],
    );
    let snapshot = current_snapshot();
    assert!(
        !group_at(&snapshot, 1).is_working,
        "中断后折叠组不得继续显示 Working"
    );
}

/// 历史回放（phase == ReplayingHistory）永不标记——即使 `current_turn` 里还留着
/// 上一帧的工作组。
#[test]
#[serial]
fn test_replay_phase_never_marks_a_working_group() {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[text("正文 A", "m1"), tool_started("t1"), tool_ended("t1")],
    );
    assert!(group_at(&current_snapshot(), 1).is_working);

    state.phase = crate::kit::acp_events::SessionPhase::ReplayingHistory;
    crate::kit::acp_events::push_view_models(&mut state);
    let snapshot = current_snapshot();
    assert!(
        matches!(
            &snapshot.items[1],
            TuiRenderUnit::TuiCollapsedGroup(group) if !group.is_working
        ),
        "回放阶段不得点亮 Working：items={:?}",
        snapshot.items
    );
}

// ---------------------------------------------------------------------------
// 并发回归：手动折叠 vs 发布（A05 竞态）
// ---------------------------------------------------------------------------

/// 竞态夹具：正文 A + 过程段 + 正文 B → 组 [1]（默认折叠）。
///
/// 发布探针只认这组 `(session_id, request_id)`——同进程并发运行的其他测试的
/// 发布不会消费掉探针。
fn interleave_fixture() -> super::BridgeState {
    let mut state = prompt_state();
    dispatch_all(
        &mut state,
        &[
            text("正文 A", "m1"),
            tool_started("t1"),
            tool_ended("t1"),
            text("正文 B", "m2"),
        ],
    );
    state.active_session_id = "publication-interleave-test".into();
    state.current_request_id = Some("publication-interleave-test".into());
    state
}

fn clear_interleave_fixture() {
    crate::kit::acp_events::render::disarm_publication_interleave_hook();
    crate::kit::fold_overrides::clear();
    crate::kit::acp_events::render::reset_body_gap_group_cache();
}

/// [A05 回归] 点击落在「构建完成、尚未取 VIEW_MODELS 写锁」之间时，发布必须
/// 发现 generation 前进并重建，而不是用旧折叠结果整体覆盖点击。
///
/// 红（无重试）：发布用点击前的折叠结果整体覆盖 → 组回 Collapsed。
/// 绿：第一次构建作废、重建一次，发布快照与覆盖表都保持 Expanded。
#[test]
#[serial]
fn test_interleaved_fold_click_is_not_overwritten_by_publication() {
    crate::kit::acp_events::render::disarm_publication_interleave_hook();
    let mut state = interleave_fixture();
    let group_idx = 1usize;
    let snapshot = current_snapshot();
    let group = group_at(&snapshot, group_idx).clone();
    assert_eq!(group.fold, FoldState::Collapsed, "基线组默认折叠");
    let group_key = group.key.clone();
    let generation_before = snapshot.generation;

    let builds = Arc::new(AtomicUsize::new(0));
    let probe_builds = Arc::clone(&builds);
    crate::kit::acp_events::render::arm_publication_interleave_hook(&state, move || {
        // 每次构建后都会进入；只在第一次模拟点击（一次性交错）。
        if probe_builds.fetch_add(1, Ordering::SeqCst) > 0 {
            return;
        }
        // 与 `apply_fold_toggle` 一致：VM 写锁 → FOLD_OVERRIDES 写 → 当帧 COW
        // set + recompute_hash → generation+1。
        let view_models = VIEW_MODELS.state();
        let mut clicked = view_models.write();
        crate::kit::fold_overrides::insert(FoldKey::Group(group_key.clone()), FoldState::Expanded);
        let Some(TuiRenderUnit::TuiCollapsedGroup(mut group)) =
            clicked.items.get(group_idx).cloned()
        else {
            panic!("点击时组 [{group_idx}] 必须仍在快照中");
        };
        group.fold = FoldState::Expanded;
        group.recompute_hash();
        clicked
            .items
            .set(group_idx, TuiRenderUnit::TuiCollapsedGroup(group));
        clicked.generation = clicked.generation.wrapping_add(1);
    });

    crate::kit::acp_events::push_view_models(&mut state);

    let published = current_snapshot();
    let publication = crate::kit::atoms::TRANSCRIPT_PUBLICATION.get();
    assert_eq!(
        group_at(&published, group_idx).fold,
        FoldState::Expanded,
        "并发点击的展开态必须存活到发布快照：{:?}",
        published.items
    );
    assert_eq!(
        builds.load(Ordering::SeqCst),
        2,
        "generation 冲突后必须重建一次（1 次重试）"
    );
    assert_eq!(
        published.generation,
        generation_before + 2,
        "点击推进 1 次、发布再推进 1 次"
    );
    assert_eq!(state.generation, published.generation);
    assert_eq!(
        publication.generation, published.generation,
        "TRANSCRIPT_PUBLICATION 必须与快照同代"
    );
    assert_eq!(
        publication.previous_generation,
        generation_before + 1,
        "previous_generation 取成功构建的起点（点击后的 generation）"
    );
    assert!(
        publication.changed_from <= group_idx,
        "重建后 Transcript 必须重扫组槽位：changed_from={} group={group_idx}",
        publication.changed_from
    );

    clear_interleave_fixture();
}

/// 无并发点击时不得多跑构建：一次发布只构建并提交一次（重试逻辑不侵蚀
/// 正常路径）。
#[test]
#[serial]
fn test_publication_builds_once_without_interleaved_click() {
    crate::kit::acp_events::render::disarm_publication_interleave_hook();
    let mut state = interleave_fixture();
    let group_idx = 1usize;
    let generation_before = current_snapshot().generation;

    let builds = Arc::new(AtomicUsize::new(0));
    let probe_builds = Arc::clone(&builds);
    crate::kit::acp_events::render::arm_publication_interleave_hook(&state, move || {
        probe_builds.fetch_add(1, Ordering::SeqCst);
    });

    crate::kit::acp_events::push_view_models(&mut state);

    let published = current_snapshot();
    let publication = crate::kit::atoms::TRANSCRIPT_PUBLICATION.get();
    assert_eq!(builds.load(Ordering::SeqCst), 1, "无并发点击时只构建一次");
    assert_eq!(published.generation, generation_before + 1);
    assert_eq!(publication.previous_generation, generation_before);
    assert_eq!(
        group_at(&published, group_idx).fold,
        FoldState::Collapsed,
        "无点击时组保持默认折叠"
    );

    clear_interleave_fixture();
}

#[test]
#[serial]
fn history_page_regroups_only_the_seam_and_matches_a_cold_publication() {
    use crate::kit::tui_render_unit::{TuiSystemNote, TuiUserBubble};
    let mut state = super::make_fold_test_state();
    let note = |n| {
        TuiRenderUnit::TuiSystemNote(TuiSystemNote {
            text: format!("note {n}"),
            level: TuiNoteLevel::Info,
            content_hash: n,
            standalone: false,
        })
    };
    let user = |n| TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(format!("user {n}")));
    state.committed = std::iter::once(note(0)).chain((1..650).map(user)).collect();
    crate::kit::acp_events::push_view_models(&mut state);
    let old = current_snapshot();
    state.committed.push_front(note(700));
    state.committed.push_front(user(700));
    crate::kit::acp_events::push_view_models(&mut state);
    let moved = current_snapshot();
    // The previous head group absorbs the adjoining new note. A retained interior chunk is
    // shared by both snapshots even beyond the 512 incremental cut hints.
    assert!(
        moved.items.iter().any(
            |unit| matches!(unit, TuiRenderUnit::TuiCollapsedGroup(group) if group.count == 2)
        )
    );
    let offset = moved.items.len() - old.items.len();
    assert!(std::ptr::eq(&old.items[500], &moved.items[500 + offset]));
    crate::kit::acp_events::render::reset_body_gap_group_cache();
    crate::kit::acp_events::push_view_models(&mut state);
    assert_eq!(moved.items, current_snapshot().items);
    state.committed.push_back(note(701));
    crate::kit::acp_events::push_view_models(&mut state);
    let appended = current_snapshot();
    crate::kit::acp_events::render::reset_body_gap_group_cache();
    crate::kit::acp_events::push_view_models(&mut state);
    assert_eq!(appended.items, current_snapshot().items);
}

#[test]
#[serial]
fn history_page_session_reset_during_publication_cannot_republish_old_rows() {
    use crate::kit::acp_events::render;
    use crate::kit::atoms::{ACTIVE_SESSION_ID, BRIDGE_RESET_COUNTER};
    use crate::kit::tui_render_unit::TuiUserBubble;
    let mut state = interleave_fixture();
    let old_session = ACTIVE_SESSION_ID.state().read().clone();
    let old_reset = BRIDGE_RESET_COUNTER.get();
    state
        .committed
        .push_back(TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(
            "old A history".repeat(1000),
        )));
    crate::kit::acp_events::push_view_models(&mut state);
    assert!(render::debug_cache_lengths().1.is_some());
    render::arm_publication_interleave_hook(&state, || {
        crate::kit::session_boundary::project_session_boundary(Some("history-page-session-B"));
    });
    crate::kit::acp_events::push_view_models(&mut state);
    let after = current_snapshot();
    assert_eq!(after.generation, 0);
    assert!(after.items.is_empty());
    assert_eq!(render::debug_cache_lengths(), (None, None));
    assert_eq!(state.folded_history.debug_cached_len(), 0);
    assert_eq!(BRIDGE_RESET_COUNTER.get(), old_reset.wrapping_add(1));
    render::disarm_publication_interleave_hook();
    *ACTIVE_SESSION_ID.state().write() = old_session;
    BRIDGE_RESET_COUNTER.set(old_reset);
    clear_interleave_fixture();
}
