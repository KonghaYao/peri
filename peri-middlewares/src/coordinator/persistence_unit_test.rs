//! 只攻击授权上下文和回执失配，真实 MCP / MQ 链见 persistence_test。
use super::{Phase, ReviewWindow, ToolCall, ToolResult};
use peri_acp_types::interaction::InteractionAttribution;
use peri_acp_types::session::ExecutionBinding;
use peri_acp_types::tools::{ToolExecutionEvidence, ToolExecutionStatus};
use serde_json::json;
use sha2::{Digest, Sha256};

fn created() -> ReviewWindow {
    ReviewWindow {
        owner: InteractionAttribution::model_turn(
            "s",
            ExecutionBinding {
                turn_id: Default::default(),
                attempt_id: Default::default(),
            },
        ),
        prior_goal: super::IdleGoal::Absent,
        bound_call: Some("call".into()),
        phase: Phase::Created("new".into()),
    }
}

fn write() -> (ToolCall, ToolResult) {
    let call = ToolCall::new(
        "call",
        "Kanban",
        json!({"action":"update_task","task_id":"new","status":"ready"}),
    );
    let mut result = ToolResult::success(
        "call",
        "Kanban",
        json!({"task":{
            "owner_session":"s","id":"new","attempts":0,"status":"ready","item_counts":{"total":1},
            "stale_dispatch":false,"unverified_dispatch":false,"blocked_by":[]
        }})
        .to_string(),
    );
    result.execution = Some(ToolExecutionEvidence {
        status: ToolExecutionStatus::Completed,
        output_ref: None,
        output_truncated: false,
        task_id: None,
        exit_code: None,
    });
    (call, result)
}

#[test]
fn scoped_receipt_required_even_when_other_cards_are_ready() {
    let mut run = created();
    assert!(run.observe(&[write()]).is_some());
    assert!(matches!(run.phase, Phase::Ready(_)));
    for (field, value) in [
        ("owner_session", json!("someone-else")),
        ("id", json!("other")),
        ("attempts", json!(1)),
        ("executor_task_id", json!("bg-x")),
        ("child_thread_id", json!("child-x")),
        ("verifier_task_id", json!("verifier-x")),
        ("stale_dispatch", json!(true)),
        ("unverified_dispatch", json!(true)),
        ("blocked_by", json!(["a"])),
        ("item_counts", json!({"total":0})),
        ("status", json!("cancelled")),
    ] {
        let (call, mut r) = write();
        let mut board: serde_json::Value = serde_json::from_str(&r.output).unwrap();
        board["task"][field] = value;
        board["ready_candidates"] = json!([{"id":"new"}]);
        r.output = board.to_string();
        assert!(created().observe(&[(call, r)]).is_none(), "{field}");
    }
}

#[test]
fn no_replay_inference_or_incomplete_evidence() {
    let mut fresh = created();
    fresh.phase = Phase::Open;
    assert!(fresh.observe(&[write()]).is_none());
    assert!(created().observe(&[write(), write()]).is_none());
    let (call, mut result) = write();
    result.tool_call_id = "other".into();
    assert!(created().observe(&[(call, result)]).is_none());
    for error in 0..5 {
        let (call, mut r) = write();
        match error {
            0 => r.is_error = true,
            1 => r.execution = None,
            2 => r.execution.as_mut().unwrap().status = ToolExecutionStatus::TimedOut,
            3 => r.execution.as_mut().unwrap().output_truncated = true,
            _ => r.output.push_str("\n[Execution status: completed] extra"),
        }
        assert!(created().observe(&[(call, r)]).is_none());
    }
}

#[test]
fn reviewed_prompt_bytes_and_single_copy_are_stable() {
    fn digest(text: &str) -> String {
        use std::fmt::Write as _;
        let mut hex = String::with_capacity(64);
        for byte in Sha256::digest(text.as_bytes()) {
            write!(&mut hex, "{byte:02x}").unwrap();
        }
        hex
    }
    // 升级来源时同时复核 NOTICE 的原文范围，不能整段改写。
    let prompt = super::super::prompt_contribution_text();
    let prompt = prompt.as_ref();
    let (base, extra) = prompt.split_once("\n\n## Scope\n").unwrap();
    assert_eq!(
        digest(base),
        "b686fe2e8fb5089dfb1717b10ab49647e7d1d573f06b0d67a0e0e28efe2f1e51"
    );
    assert_eq!(extra.matches("## Persistence").count(), 1);
    assert_eq!(extra.matches("Completion audit:").count(), 1);
    assert_eq!(
        digest(prompt),
        "ecca3866694e2d13485a0c827bdf6de31046b7fd9b8a8666d80ef70934311647"
    );
}

#[test]
fn only_the_same_previously_completed_goal_can_be_ignored() {
    use peri_agent::goal::{GoalStatus, GoalViewSnapshot};
    let check = |status, id: Option<&str>| {
        super::idle_goal(GoalViewSnapshot {
            status,
            goal_id: id.map(str::to_owned),
            ..Default::default()
        })
    };
    assert_eq!(check(None, None), Some(super::IdleGoal::Absent));
    for status in [GoalStatus::Active, GoalStatus::Blocked] {
        assert_eq!(check(Some(status), Some("a")), None);
    }
    let complete = Some(GoalStatus::Complete);
    assert_eq!(check(complete, None), None);
    assert_ne!(check(complete, Some("a")), check(None, None));
    assert_ne!(check(complete, Some("a")), check(complete, Some("b")));
    assert_eq!(
        check(complete, Some("a")),
        Some(super::IdleGoal::Completed("a".into()))
    );
}
