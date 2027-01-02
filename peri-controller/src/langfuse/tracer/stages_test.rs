use crate::langfuse::tracer::stages::MqDrainedStats;
use crate::langfuse::tracer::stages::StageSpans;
use peri_agent::agent::events::{Stage, StageStatus};

#[test]
fn test_on_stage_start_returns_handle() {
    let mut s = StageSpans::new();
    let (h, _replaced) = s.on_stage_start("main", Stage::Reason, "turn_1", "trace_1", "agent_obs");
    assert!(h.span_id.starts_with("span_"));
    assert_eq!(s.active_stage("main"), Some(Stage::Reason));
}

#[test]
fn test_on_stage_end_clears_active() {
    let mut s = StageSpans::new();
    let (h, _replaced) = s.on_stage_start("main", Stage::Reason, "turn_1", "trace_1", "agent_obs");
    s.on_stage_end("main", &h, StageStatus::Done);
    assert_eq!(s.active_stage("main"), None);
}

#[test]
fn test_nested_stages_auto_finish_previous() {
    let mut s = StageSpans::new();
    let (_h1, _replaced) =
        s.on_stage_start("main", Stage::Receive, "turn_1", "trace_1", "agent_obs");
    let (_h2, _replaced) =
        s.on_stage_start("main", Stage::Reason, "turn_1", "trace_1", "agent_obs");
    assert_eq!(s.active_stage("main"), Some(Stage::Reason));
}

#[test]
fn test_double_end_early_return() {
    let mut s = StageSpans::new();
    let (h, _replaced) = s.on_stage_start("main", Stage::Reason, "turn_1", "trace_1", "agent_obs");
    s.on_stage_end("main", &h, StageStatus::Done);
    s.on_stage_end("main", &h, StageStatus::Done); // 二次 end 不应 panic
}

#[test]
fn mismatched_stage_end_does_not_clear_active_stage_of_same_or_other_agent() {
    let mut s = StageSpans::new();
    let (active, _) = s.on_stage_start("child", Stage::Reason, "turn_1", "trace_1", "agent_obs");
    let (other, _) = s.on_stage_start("other", Stage::Act, "turn_1", "trace_1", "agent_obs");
    let stale = crate::langfuse::tracer::stages::StageHandle {
        span_id: "span_stale".to_string(),
        stage: Stage::Reason,
        start_time: active.start_time.clone(),
        trace_id: active.trace_id.clone(),
        parent_observation_id: active.parent_observation_id.clone(),
    };
    assert!(
        !s.on_stage_end("child", &stale, StageStatus::Done),
        "mismatched handle must be skipped"
    );
    assert_eq!(
        s.active_handle("child").map(|h| h.span_id.clone()),
        Some(active.span_id.clone()),
        "stale StageEnded must not clear the active slot"
    );
    assert_eq!(
        s.active_handle("other").map(|h| h.span_id.clone()),
        Some(other.span_id.clone())
    );
}

#[test]
fn test_on_mq_drained_writes_to_receive() {
    let mut s = StageSpans::new();
    let (_h, _replaced) =
        s.on_stage_start("main", Stage::Receive, "turn_1", "trace_1", "agent_obs");
    s.on_mq_drained(
        "main",
        MqDrainedStats {
            prompt: 2,
            defer: 1,
            info: 0,
            oldest_enqueued_at: Some("2026-07-14T10:00:00.000000Z".to_string()),
        },
    );
    let stats = s.mq_stats("main").expect("Receive 阶段应记录排空统计");
    assert_eq!((stats.prompt, stats.defer, stats.info), (2, 1, 0));
    assert_eq!(
        stats.oldest_enqueued_at.as_deref(),
        Some("2026-07-14T10:00:00.000000Z")
    );
}

#[test]
fn test_on_mq_drained_outside_receive_no_op() {
    let mut s = StageSpans::new();
    let (_h, _replaced) = s.on_stage_start("main", Stage::Reason, "turn_1", "trace_1", "agent_obs");
    s.on_mq_drained(
        "main",
        MqDrainedStats {
            prompt: 2,
            defer: 1,
            info: 0,
            oldest_enqueued_at: None,
        },
    );
    assert!(s.mq_stats("main").is_none());
}

#[test]
fn test_on_workflow_start_creates_child_span() {
    let mut s = StageSpans::new();
    let (_h, _replaced) = s.on_stage_start("main", Stage::Act, "turn_1", "trace_1", "agent_obs");
    let w = s
        .on_workflow_start("wf_1", "plan summary")
        .expect("the on workflow start fixture result is required for this assertion");
    assert!(w.span_id.starts_with("span_"));
}

#[test]
fn test_on_workflow_start_outside_act_no_op() {
    let mut s = StageSpans::new();
    let (_h, _replaced) = s.on_stage_start("main", Stage::Reason, "turn_1", "trace_1", "agent_obs");
    let w = s.on_workflow_start("wf_1", "plan");
    assert!(w.is_none(), "Reason 阶段不应创建 workflow span");
}

#[test]
fn test_on_workflow_end_returns_stats() {
    let mut s = StageSpans::new();
    let (_h, _replaced) = s.on_stage_start("main", Stage::Act, "turn_1", "trace_1", "agent_obs");
    s.on_workflow_start("wf_1", "plan");
    let end = s
        .on_workflow_end("wf_1", 3, 10)
        .expect("should return Some");
    assert_eq!(end.agents_spawned, 3);
    assert_eq!(end.tool_calls, 10);
}

#[test]
fn workflow_duplicate_start_keeps_original_identity_time_plan_and_parent() {
    let mut stages = StageSpans::new();
    stages.on_stage_start("main", Stage::Act, "trace", "turn", "parent");
    let first = stages
        .on_workflow_start("wf", "original plan")
        .expect("the on workflow start fixture result is required for this assertion")
        .clone();
    let second = stages
        .on_workflow_start("wf", "replacement plan")
        .expect("the on workflow start fixture result is required for this assertion");
    assert_eq!(second.span_id, first.span_id);
    assert_eq!(second.start_time, first.start_time);
    assert_eq!(second.plan, "original plan");
    assert_eq!(second.parent_observation_id, "parent");
    let ended = stages
        .on_workflow_end("wf", 2, 3)
        .expect("the on workflow end fixture result is required for this assertion");
    assert_eq!(ended.start.span_id, first.span_id);
    assert!(stages.on_workflow_end("wf", 4, 5).is_none());
}

#[test]
fn workflow_closure_is_scoped_to_original_main_stage() {
    let mut stages = StageSpans::new();
    let (main, _) = stages.on_stage_start("main", Stage::Act, "trace", "turn", "parent");
    let (child, _) = stages.on_stage_start("child", Stage::Act, "trace", "turn", "child-parent");
    stages.on_workflow_start("wf", "plan");
    assert!(stages.take_workflows_for_stage(&child.span_id).is_empty());
    let records = stages.take_workflows_for_stage(&main.span_id);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].plan, "plan");
    assert!(stages.on_workflow_end("wf", 2, 3).is_none());
    assert!(stages.take_workflows_for_stage(&main.span_id).is_empty());
}
