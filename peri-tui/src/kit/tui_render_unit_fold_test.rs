//! 折叠状态机、折叠键与键控口径回归（随 tui_render_unit 测试模块编译）。

use super::super::{
    EntryStatus, FoldKey, FoldState, FoldTarget, FoldToggle, TuiAssistantBubble, TuiCollapsedGroup,
    TuiDivider, TuiNoteLevel, TuiReasoningBlock, TuiRenderUnit, TuiSubAgentGroup, TuiSystemNote,
    TuiSystemReminder, TuiTodoSummary, TuiToolCard, TuiToolPresentation, TuiUserBubble,
    entry_status_code, fold_for_status, fold_for_unkeyed_reasoning, fold_state_code, fold_state_of,
    toggle_fold,
};
use super::ask_user_block_base;

// ── 折叠状态机（spec §7 表）───────────────────────────────────────────────

#[test]
fn test_fold_for_status_matches_spec_table() {
    // spec §7 表原表逐项对照——折叠策略的唯一单点。
    use EntryStatus::*;
    use FoldState::*;
    use FoldTarget::*;
    // user / assistant 永远展开
    assert_eq!(fold_for_status(User, Running), Expanded);
    assert_eq!(fold_for_status(User, Completed), Expanded);
    assert_eq!(fold_for_status(Assistant, Running), Expanded);
    assert_eq!(fold_for_status(Assistant, Completed), Expanded);
    assert_eq!(fold_for_status(Assistant, Error), Expanded);
    // reasoning：过程 entry 默认单行——running/completed/error 均为 Collapsed
    // （点击 header 才展开；Preview 只由用户 Space 覆盖进入）
    assert_eq!(fold_for_status(Reasoning, Running), Collapsed);
    assert_eq!(fold_for_status(Reasoning, Completed), Collapsed);
    assert_eq!(fold_for_status(Reasoning, Error), Collapsed);
    // tool：同样默认单行——运行中不展示 tail，完成后高度不变
    assert_eq!(fold_for_status(Tool, Running), Collapsed);
    assert_eq!(fold_for_status(Tool, Completed), Collapsed);
    assert_eq!(fold_for_status(Tool, Error), Collapsed);
    // subagent：Collapsed + live summary → Collapsed → Expanded summary
    assert_eq!(fold_for_status(SubAgent, Running), Collapsed);
    assert_eq!(fold_for_status(SubAgent, Completed), Collapsed);
    assert_eq!(fold_for_status(SubAgent, Error), Expanded);
    // system：Collapsed → Collapsed → Expanded summary
    assert_eq!(fold_for_status(System, Running), Collapsed);
    assert_eq!(fold_for_status(System, Completed), Collapsed);
    assert_eq!(fold_for_status(System, Error), Expanded);
    // interaction：Expanded → Expanded（答毕完整展示，用户需求）→ Expanded
    assert_eq!(fold_for_status(Interaction, Running), Expanded);
    assert_eq!(fold_for_status(Interaction, Completed), Expanded);
    assert_eq!(fold_for_status(Interaction, Error), Expanded);
    // 无身份 reasoning 不能折叠（无法写覆盖键）：流式段保留可见 preview，
    // 完成态完整可见——不隐藏无法展开的正文。
    assert_eq!(fold_for_unkeyed_reasoning(Running), Preview);
    assert_eq!(fold_for_unkeyed_reasoning(Completed), Expanded);
}

#[test]
fn test_fold_and_status_codes_deterministic_and_distinct() {
    // [G1] hash 代码必须确定性且互不相同——状态混淆会破坏缓存重建。
    assert_eq!(fold_state_code(FoldState::Collapsed), 1);
    assert_eq!(fold_state_code(FoldState::Preview), 2);
    assert_eq!(fold_state_code(FoldState::Expanded), 3);
    assert_eq!(entry_status_code(EntryStatus::Running), 1);
    assert_eq!(entry_status_code(EntryStatus::Completed), 2);
    assert_eq!(entry_status_code(EntryStatus::Error), 3);
}

#[test]
fn test_reasoning_collapsed_accessor_maps_fold() {
    // 渲染层经 collapsed() 访问器保持二元语义（Slice 3 前零视觉变化）。
    let collapsed = TuiReasoningBlock {
        text: "t".into(),
        fold: FoldState::Collapsed,
        status: EntryStatus::Completed,
        is_running: false,
        started_at: None,
        duration_ms: None,
    };
    let preview = TuiReasoningBlock {
        text: "t".into(),
        fold: FoldState::Preview,
        status: EntryStatus::Running,
        is_running: true,
        started_at: None,
        duration_ms: None,
    };
    let expanded = TuiReasoningBlock {
        text: "t".into(),
        fold: FoldState::Expanded,
        status: EntryStatus::Completed,
        is_running: false,
        started_at: None,
        duration_ms: None,
    };
    assert!(collapsed.collapsed());
    assert!(!preview.collapsed());
    assert!(!expanded.collapsed());
}

/// [Slice 4] FoldKey::Interaction 键控与 Hash/PartialEq。
#[test]
fn test_fold_key_interaction_roundtrip() {
    let k = FoldKey::Interaction("rid-9".into());
    assert_eq!(k, FoldKey::Interaction("rid-9".into()));
    assert_ne!(k, FoldKey::Interaction("other".into()));
    assert_ne!(k, FoldKey::Tool("rid-9".into()), "不同变体不相等");
}

// ── 折叠键 / 状态机单点（主时间线与详情面板同构）────────────────────────────

fn keyed_bubble(message_id: Option<&str>) -> TuiAssistantBubble {
    let mut bubble = TuiAssistantBubble {
        text: "answer".into(),
        reasoning: Some(TuiReasoningBlock {
            text: "thought".into(),
            fold: FoldState::Preview,
            status: EntryStatus::Completed,
            is_running: false,
            started_at: None,
            duration_ms: None,
        }),
        message_id: message_id.map(str::to_owned),
        started_at: None,
        duration_ms: None,
        content_hash: 0,
    };
    bubble.recompute_hash();
    bubble
}

fn keyed_tool() -> TuiToolCard {
    let mut tool = TuiToolCard {
        images: Vec::new(),
        images_omitted: 0,
        tool_id: "tool-1".into(),
        tool_name: "Bash".into(),
        input_summary: "echo hi".into(),
        output_summary: "hi".into(),
        is_error: false,
        is_running: false,
        running_duration_ms: None,
        completed_duration_ms: None,
        diff: None,
        presentation: TuiToolPresentation::Generic,
        fold: FoldState::Expanded,
        user_modified: false,
        tool_calls_count: 0,
        content_hash: 0,
    };
    tool.recompute_hash();
    tool
}

fn keyed_group() -> TuiCollapsedGroup {
    let mut group = TuiCollapsedGroup {
        key: "tool:t1".into(),
        title: "Read 1".into(),
        count: 1,
        failed_count: 0,
        view_models: vec![],
        fold: FoldState::Collapsed,
        is_working: false,
        content_hash: 0,
    };
    group.recompute_hash();
    group
}

fn keyed_subagent() -> TuiSubAgentGroup {
    let mut group = TuiSubAgentGroup {
        instance_id: "instance-7".into(),
        agent_id: "agent-7".into(),
        agent_name: "explorer".into(),
        view_models: im::Vector::new(),
        preview_omitted: false,
        collapsed: false,
        is_running: false,
        is_background: false,
        is_error: false,
        error_reason: None,
        fold: FoldState::Collapsed,
        user_modified: false,
        content_hash: 0,
    };
    group.recompute_hash();
    group
}

/// 10 个 `TuiRenderUnit` 变体的折叠键一致性：可折叠变体按 ACP 身份键控，
/// 其余（user / system note / divider / todo）无折叠能力；键与当前状态同门槛。
#[test]
fn fold_key_parity_all_variants() {
    let mut reminder = TuiSystemReminder::legacy("maintenance notice".into());
    reminder.fold = FoldState::Expanded;
    let reminder_key = FoldKey::SystemReminder(reminder.reminder_id);
    let ask = ask_user_block_base();
    let ask_key = FoldKey::Interaction("rid-1".into());

    let cases: Vec<(TuiRenderUnit, Option<(FoldKey, FoldState)>)> = vec![
        (
            TuiRenderUnit::TuiUserBubble(TuiUserBubble::new("hi".into())),
            None,
        ),
        (
            TuiRenderUnit::TuiAssistantBubble(keyed_bubble(Some("msg-1")).into()),
            Some((FoldKey::Reasoning("msg-1".into()), FoldState::Preview)),
        ),
        (
            TuiRenderUnit::TuiToolCard(keyed_tool()),
            Some((FoldKey::Tool("tool-1".into()), FoldState::Expanded)),
        ),
        (
            TuiRenderUnit::TuiSystemNote(TuiSystemNote {
                text: "note".into(),
                level: TuiNoteLevel::Info,
                content_hash: 0,
                standalone: false,
            }),
            None,
        ),
        (
            TuiRenderUnit::TuiSystemReminder(reminder),
            Some((reminder_key, FoldState::Expanded)),
        ),
        (
            TuiRenderUnit::TuiSubAgentGroup(keyed_subagent()),
            Some((FoldKey::SubAgent("instance-7".into()), FoldState::Collapsed)),
        ),
        (
            TuiRenderUnit::TuiCollapsedGroup(keyed_group()),
            Some((FoldKey::Group("tool:t1".into()), FoldState::Collapsed)),
        ),
        (
            TuiRenderUnit::TuiDivider(TuiDivider {
                label: None,
                content_hash: 0,
            }),
            None,
        ),
        (
            TuiRenderUnit::TuiAskUserBlock(ask),
            Some((ask_key, FoldState::Expanded)),
        ),
        (
            TuiRenderUnit::TuiTodoSummary(TuiTodoSummary::new("1/2 tasks".into())),
            None,
        ),
    ];
    assert_eq!(cases.len(), 10, "覆盖全部 TuiRenderUnit 变体");

    for (vm, expected) in &cases {
        assert_eq!(
            FoldKey::of(vm),
            expected.as_ref().map(|(key, _)| key.clone()),
            "折叠键必须与唯一键控口径一致: {vm:?}"
        );
        assert_eq!(
            fold_state_of(vm),
            expected.as_ref().map(|(_, state)| *state),
            "当前状态与键同门槛: {vm:?}"
        );
    }
    let mut keys: Vec<FoldKey> = cases
        .iter()
        .filter_map(|(_, expected)| expected.as_ref().map(|(key, _)| key.clone()))
        .collect();
    keys.sort_by_cached_key(|key| format!("{key:?}"));
    keys.dedup();
    assert_eq!(keys.len(), 6, "六个可折叠变体各自产生独立键");
}

/// 缺稳定身份（无 message_id 的 reasoning / 无 request_id 的 interaction）
/// 与不可折叠变体一样不可键控——不能写覆盖表，也不能折叠隐藏正文。
#[test]
fn fold_key_requires_stable_identity() {
    let unkeyed_reasoning = TuiRenderUnit::TuiAssistantBubble(keyed_bubble(None).into());
    assert_eq!(FoldKey::of(&unkeyed_reasoning), None);
    assert_eq!(fold_state_of(&unkeyed_reasoning), None);

    let mut no_reasoning = keyed_bubble(Some("msg-2"));
    no_reasoning.reasoning = None;
    no_reasoning.recompute_hash();
    assert_eq!(
        FoldKey::of(&TuiRenderUnit::TuiAssistantBubble(no_reasoning.into())),
        None,
        "正文 bubble 无 reasoning 块 → 无折叠键"
    );

    let mut ask = ask_user_block_base();
    ask.request_id = None;
    let ask = TuiRenderUnit::TuiAskUserBlock(ask);
    assert_eq!(FoldKey::of(&ask), None);
    assert_eq!(fold_state_of(&ask), None);
}

/// 折叠状态机 3 态 × 2 动作的完整矩阵（Enter/单击 vs Space）。
#[test]
fn toggle_fold_state_machine_matrix() {
    let cases = [
        (
            FoldToggle::Expand,
            FoldState::Collapsed,
            FoldState::Expanded,
        ),
        (
            FoldToggle::Expand,
            FoldState::Expanded,
            FoldState::Collapsed,
        ),
        (FoldToggle::Expand, FoldState::Preview, FoldState::Collapsed),
        (
            FoldToggle::Preview,
            FoldState::Collapsed,
            FoldState::Preview,
        ),
        (FoldToggle::Preview, FoldState::Expanded, FoldState::Preview),
        (
            FoldToggle::Preview,
            FoldState::Preview,
            FoldState::Collapsed,
        ),
    ];
    for (toggle, current, expected) in cases {
        assert_eq!(
            toggle_fold(current, toggle),
            expected,
            "{toggle:?} on {current:?}"
        );
    }
}
