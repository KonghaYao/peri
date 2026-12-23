use super::{recovered_child_output, ChildRunReplies};
use crate::session::executor::{PromptResult, PromptStopReason};
use peri_acp_types::identity::AttemptId;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session::{ExecutionBinding, ExecutionFailure, TurnId};
use peri_acp_types::store::PersistedPayload;

#[test]
fn recovered_output_requires_a_bound_successful_and_durable_child_turn() {
    // 即便失败路径返回了部分正文，六项条件也必须同时满足。
    const CHILD: u8 = 1;
    const BOUND: u8 = 2;
    const OK: u8 = 4;
    const NO_FAILURE: u8 = 8;
    const CONSISTENT: u8 = 16;
    const END_TURN: u8 = 32;
    const ALL: u8 = CHILD | BOUND | OK | NO_FAILURE | CONSISTENT | END_TURN;
    for flags in 0..=ALL {
        let has = |flag| flags & flag != 0;
        let replies = has(CHILD).then(|| ChildRunReplies::capture_active(&[]));
        let result = PromptResult {
            execution_binding: has(BOUND).then(|| ExecutionBinding {
                turn_id: TurnId::new(),
                attempt_id: AttemptId::new(),
            }),
            ok: has(OK),
            failure: (!has(NO_FAILURE)).then(ExecutionFailure::missing_result),
            persistence_inconsistent: !has(CONSISTENT),
            stop_reason: if has(END_TURN) {
                PromptStopReason::EndTurn
            } else {
                PromptStopReason::Cancelled
            },
            persisted_payloads: vec![PersistedPayload::Message(BaseMessage::ai(" answer "))],
            ..PromptResult::default()
        };
        assert_eq!(
            recovered_child_output(replies, &result).as_deref(),
            (flags == ALL).then_some("answer"),
            "flags = {flags:06b}"
        );
    }
}
