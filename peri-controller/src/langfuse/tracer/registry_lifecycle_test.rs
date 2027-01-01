//! 异常诊断不得抹去已经打开的 AGENT observation 的关闭义务。

use crate::langfuse::tracer::registry::types::IncompleteReason;
use crate::langfuse::tracer::registry::types::SubagentStartOutcome;
use crate::langfuse::tracer::registry::types::SubagentStatus;
use crate::langfuse::tracer::registry::SubagentRegistry;

fn make_active_registry() -> (SubagentRegistry, String) {
    let mut registry = SubagentRegistry::new();
    registry.set_main_agent_id("main".to_string());
    registry.register_invocation("main", "call", &serde_json::json!({}), "parent-stage");
    let SubagentStartOutcome::Joined { obs, .. } =
        registry.on_subagent_start("main", "child", "worker", false)
    else {
        panic!("子 agent 必须已 join 并打开 observation");
    };
    (registry, obs.observation_id)
}

/// [回归测试] 重复 Start 将状态改为 Incomplete，旧 cleanup 只看 Active/StopReceived，
/// 因此已经打开的 observation 永远不会关闭。
#[test]
fn test_duplicate_start_turn_end_closes_open_observation_once() {
    let (mut registry, observation_id) = make_active_registry();
    assert!(matches!(
        registry.on_subagent_start("main", "child", "worker", false),
        SubagentStartOutcome::Duplicate
    ));
    let closed = registry.cleanup_turn_end();
    assert_eq!(closed.len(), 1, "异常诊断不能丢失已打开观测的收尾");
    assert_eq!(closed[0].observation_id, observation_id);
    assert_eq!(
        closed[0].incomplete_reason,
        Some(IncompleteReason::DuplicateStart)
    );
    assert_eq!(
        registry.status_of("child"),
        Some(&SubagentStatus::Incomplete(
            IncompleteReason::DuplicateStart
        ))
    );
    assert!(
        registry.cleanup_turn_end().is_empty(),
        "重复收尾不得重复关闭"
    );
}

/// [回归测试] StopReceived 后重复 Stop 不能让 turn-end 丢掉原结果及关闭事件。
#[test]
fn test_duplicate_stop_turn_end_closes_open_observation_once() {
    let (mut registry, observation_id) = make_active_registry();
    assert!(registry
        .on_subagent_stop("main", "child", "first result", false)
        .is_none());
    assert!(registry
        .on_subagent_stop("main", "child", "duplicate result", true)
        .is_none());
    let closed = registry.cleanup_turn_end();
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].observation_id, observation_id);
    assert_eq!(closed[0].output, "first result");
    assert!(!closed[0].is_error);
    assert_eq!(
        closed[0].incomplete_reason,
        Some(IncompleteReason::DuplicateStop)
    );
    assert!(registry.cleanup_turn_end().is_empty());
}

/// [回归测试] 后台 child 先到 Start、Stop 先于 join 到达时，父 turn 结束不能
/// 因为 PendingInvocation 状态永久保留 pending_start；应按既有 ParentLost 路径收尾。
#[test]
fn test_stopped_pending_background_start_is_released_at_turn_end() {
    let mut registry = SubagentRegistry::new();
    registry.set_main_agent_id("main".to_string());
    assert!(matches!(
        registry.on_subagent_start("main", "child-bg", "worker", true),
        SubagentStartOutcome::Pending
    ));
    assert!(registry
        .on_subagent_stop("main", "child-bg", "done", false)
        .is_none());
    assert_eq!(
        registry.status_of("child-bg"),
        Some(&SubagentStatus::PendingInvocation)
    );
    assert_eq!(
        registry.pending_starts.len(),
        1,
        "join 前 Stop 仅暂存，仍等待父 ToolStart"
    );
    assert!(
        !registry.runs_past_turn("child-bg"),
        "已收 Stop 的 PendingInvocation 不应跨 turn 保留"
    );

    let closed = registry.cleanup_turn_end();
    assert!(
        closed.is_empty(),
        "未 join 的 child 没有 AGENT observation 可关闭"
    );
    assert_eq!(
        registry.status_of("child-bg"),
        Some(&SubagentStatus::Incomplete(IncompleteReason::ParentLost))
    );
    assert!(
        registry.pending_starts.is_empty(),
        "turn 结束必须释放已停止的 pending_start"
    );
    assert_eq!(registry.incomplete_count(), 1);
}

/// [回归测试] 父链遍历不得在 32 层静默截断；后台祖先经过 40 层仍应被判定为跨 turn。
#[test]
fn test_background_ancestor_outlives_turn_beyond_32_levels() {
    let mut registry = SubagentRegistry::new();
    registry.set_main_agent_id("main".to_string());
    let depth = 40;
    let mut parent = "main".to_string();
    for level in 1..=depth {
        let child = format!("child-{level}");
        registry.register_invocation(
            &parent,
            &format!("call-{level}"),
            &serde_json::json!({}),
            "parent-stage",
        );
        assert!(matches!(
            registry.on_subagent_start(&parent, &child, "worker", level == 1),
            SubagentStartOutcome::Joined { .. }
        ));
        parent = child;
    }
    let leaf = format!("child-{depth}");
    assert!(
        registry.outlives_turn(&leaf),
        "后台祖先在 32 层之外仍必须被找到"
    );
    assert!(registry.runs_past_turn(&leaf));
}

/// [回归测试] 异常成环的父链必须终止并记录告警，而不是无限循环。
#[test]
fn test_cyclic_parent_chain_terminates() {
    let mut registry = SubagentRegistry::new();
    registry.set_main_agent_id("main".to_string());
    registry.register_invocation("main", "call-1", &serde_json::json!({}), "parent-stage");
    assert!(matches!(
        registry.on_subagent_start("main", "child-1", "worker", false),
        SubagentStartOutcome::Joined { .. }
    ));
    registry.register_invocation("child-1", "call-2", &serde_json::json!({}), "parent-stage");
    assert!(matches!(
        registry.on_subagent_start("child-1", "child-2", "worker", false),
        SubagentStartOutcome::Joined { .. }
    ));
    let key = registry
        .invocation_key_of("child-1")
        .expect("child-1 must retain its invocation key");
    registry
        .invocations
        .get_mut(&key)
        .expect("child-1 invocation must exist")
        .parent_agent_id = "child-2".to_string();
    assert!(!registry.outlives_turn("child-2"));
}

#[test]
fn test_duplicate_stop_after_closed_does_not_reopen_observation() {
    let (mut registry, observation_id) = make_active_registry();
    assert!(registry
        .on_invocation_tool_end("main", "call", "tool result", false)
        .is_none());
    let closed = registry
        .on_subagent_stop("main", "child", "done", false)
        .expect("the on subagent stop fixture result is required for this assertion");
    assert_eq!(closed.observation_id, observation_id);
    assert_eq!(closed.incomplete_reason, None);
    assert!(registry
        .on_subagent_stop("main", "child", "duplicate", true)
        .is_none());
    assert!(
        registry.cleanup_turn_end().is_empty(),
        "已关闭观测遇重复 Stop 仍保持幂等"
    );
}
