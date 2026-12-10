//! `/coordinator` 命令行为与 fail-closed 门测试。

use std::any::{Any, TypeId};
use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::command::{CommandContext, DependencyBag};
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::event::{EventSink, EventSinkError, ExecutorEvent};

use super::{CommandHandler, CommandOutcome, CommandResult, CoordinatorCommand, FeedbackLevel};

struct NoopSink;

#[async_trait]
impl EventSink for NoopSink {
    async fn push_event(
        &self,
        _session_id: &str,
        _event: &ExecutorEvent,
        _context_window: u32,
    ) -> Result<(), EventSinkError> {
        Ok(())
    }

    async fn push_done(&self, _session_id: &str, _stop_reason: &str, _request_id: Option<&str>) {}
}

fn context(mode: Option<Arc<CoordinatorMode>>, args: &str) -> CommandContext {
    let mut deps = DependencyBag::new();
    if let Some(mode) = mode {
        deps.insert(
            TypeId::of::<Arc<CoordinatorMode>>(),
            Arc::new(mode) as Arc<dyn Any + Send + Sync>,
        );
    }
    let mut ctx = CommandContext::new(
        "coordinator-test".to_string(),
        Vec::new(),
        "/tmp".to_string(),
        Arc::new(NoopSink),
        tokio_util::sync::CancellationToken::new(),
        deps,
    );
    ctx.args = args.to_string();
    ctx
}

async fn execute(mode: Option<Arc<CoordinatorMode>>, args: &str) -> CommandResult {
    match CommandHandler::execute(&CoordinatorCommand, context(mode, args)).await {
        CommandOutcome::Done(result) => result,
        _ => panic!("/coordinator 应恒 Done"),
    }
}

#[test]
fn coordinator_is_always_registered() {
    let registry = crate::session::command::CommandRegistry::new();
    super::super::register_builtins(&registry);
    let resolved = registry.resolve("/coordinator").expect("应命中");
    assert_eq!(resolved.entry.fullname, "core:coordinator");
}

#[tokio::test]
async fn no_argument_toggles_mode() {
    let mode = Arc::new(CoordinatorMode::new(true));

    let first = execute(Some(Arc::clone(&mode)), "").await;
    assert!(mode.is_active(), "首次无参调用应开启");
    let feedback = first.feedback.expect("应携带 UI 反馈");
    assert_eq!(feedback.level, FeedbackLevel::Info);
    assert!(feedback.message.contains("开启"));
    assert!(feedback.message.contains("下个 turn 生效"));
    assert!(first.messages.is_empty(), "模式反馈不得写入会话");

    let second = execute(Some(Arc::clone(&mode)), "").await;
    assert!(!mode.is_active(), "再次无参调用应关闭");
    assert!(second
        .feedback
        .expect("应携带 UI 反馈")
        .message
        .contains("关闭"));
}

#[tokio::test]
async fn explicit_on_and_off_set_mode() {
    let mode = Arc::new(CoordinatorMode::new(true));

    execute(Some(Arc::clone(&mode)), "on").await;
    assert!(mode.is_active(), "on 应显式开启");

    execute(Some(Arc::clone(&mode)), "off").await;
    assert!(!mode.is_active(), "off 应显式关闭");
}

#[tokio::test]
async fn beta_disabled_is_rejected_and_mode_stays_inactive() {
    let mode = Arc::new(CoordinatorMode::new(false));
    let result = execute(Some(Arc::clone(&mode)), "on").await;

    assert!(!mode.is_active(), "flag 关闭时不得改变模式");
    let feedback = result.feedback.expect("应携带错误反馈");
    assert_eq!(feedback.level, FeedbackLevel::Error);
    assert!(feedback.message.contains("kanban_disabled"));
}

#[tokio::test]
async fn missing_dependency_fails_closed() {
    let result = execute(None, "on").await;
    let feedback = result.feedback.expect("应携带错误反馈");
    assert_eq!(feedback.level, FeedbackLevel::Error);
    assert!(feedback.message.contains("kanban_disabled"));
}
