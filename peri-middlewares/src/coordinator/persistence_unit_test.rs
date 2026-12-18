use std::fmt::Write;
use std::sync::Arc;

use peri_acp_types::coordinator::CoordinatorMode;
use peri_agent::middleware::Middleware;
use sha2::{Digest, Sha256};

use super::{prompt_with_persistence, CoordinatorMiddleware, PROMPT_CONTRIBUTION};

fn digest(text: &str) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(text.as_bytes()) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

#[test]
fn active_requests_append_exactly_one_copy_without_changing_print_wait() {
    let mode = Arc::new(CoordinatorMode::new(true));
    let middleware = CoordinatorMiddleware::new(Arc::clone(&mode));
    mode.wait_for_board_delivery();
    mode.set_board_count(2);
    assert!(middleware.prompt_contribution().is_none());

    let expected = prompt_with_persistence(include_str!("persistence.md"));
    for active in [true, true, false, true, false] {
        mode.set_active(active);
        assert!(middleware.prompt_sections().is_empty());
        assert_eq!(
            middleware.prompt_contribution().as_deref(),
            active.then_some(expected.as_str())
        );
        assert_eq!(mode.board_wait_count(), if active { 2 } else { 0 });
    }
    assert_eq!(expected.matches("## Persistence").count(), 1);
    assert_eq!(expected.matches("Completion audit:").count(), 1);
}

#[test]
fn reviewed_board_prefix_and_codex_excerpts_match_the_pinned_sources() {
    let lf = include_str!("persistence.md").replace("\r\n", "\n");
    let prompt = prompt_with_persistence(&lf);
    assert_eq!(prompt_with_persistence(&lf.replace('\n', "\r\n")), prompt);
    assert!(!prompt.contains('\r'));
    let (base, extra) = prompt.split_once("\n\n## Scope\n\n").unwrap();
    assert_eq!(base, PROMPT_CONTRIBUTION);
    assert_eq!(
        digest(base),
        "97a53599f7c081cb6b08340268dffc743c8bce4a97ba44aca20d19a1aeeff3cc"
    );
    // NOTICE 给出上游 UTF-8 字节范围。分别锁定 7 段模型指令和 9 段 Goal 模板，
    // 摘要包含段间分隔符，不包含 Peri 的授权、证据和宿主调度规则。
    let (_, excerpts) = extra.split_once("\n\n").unwrap();
    let (model, evidence) = excerpts.split_once("\n\n## Evidence\n\n").unwrap();
    let (_, audit) = evidence.split_once("\n\n").unwrap();
    let (goal, _) = audit.split_once("\n\n## Coordinator limits").unwrap();
    assert_eq!(
        digest(model),
        "987eae055bb19921df1b711d9a4eb47f9253eb82a2130feb30f6088ec9b8b731"
    );
    assert_eq!(
        digest(goal),
        "3e045d1a0a326e2b01a2e8765aa9b3a6e313d39c2cb0e9e15e0a48b60c565e47"
    );
    assert_eq!(
        digest(&include_str!("../../NOTICE").replace("\r\n", "\n")),
        "713acc8fd6a6dd46ac2c5cbf8a7a25c938241c4060eed5a1209fcbbeb7189b3c"
    );
}

#[test]
fn persistence_stays_within_the_current_board_and_user_authority() {
    let instructions = include_str!("persistence.md");
    for rule in [
        "only to unfinished work the user authorized for this session",
        "without starting implementation",
        "Reuse compatible work",
        "The host alone claims tasks, renews leases and settles results",
        "Never redispatch blindly",
        "Honor a pause or cancellation immediately",
        "Leave blocked work blocked",
        "independent review of each implementation and any repair",
        "two consecutive rejections of distinct revisions",
        "Never retry a denied action without new authorization",
        "yield to the host without polling",
    ] {
        assert!(instructions.contains(rule), "missing {rule}");
    }
    for obsolete in [
        "Kanban",
        "Workflow",
        "executor_task_id",
        "child_thread_id",
        "verifier_task_id",
    ] {
        assert!(!instructions.contains(obsolete), "obsolete {obsolete}");
    }
}
