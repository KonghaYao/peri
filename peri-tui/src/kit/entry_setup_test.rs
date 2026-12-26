//! setup pass 决策纯函数的单元测试。
use super::SetupPassOutcome::{Cancelled, Continue, ExitAfterSetup, SetupIncomplete};
use super::{setup_pass_draft, setup_pass_outcome, setup_pass_required};
#[test]
fn setup_pass_required_covers_needs_setup_and_setup_only() {
    assert!(setup_pass_required(true, false));
    assert!(setup_pass_required(false, true));
    assert!(setup_pass_required(true, true));
}
#[test]
fn configured_user_skips_the_setup_pass() {
    assert!(!setup_pass_required(false, false));
}
#[test]
fn setup_pass_outcome_completed_continues_or_exits() {
    assert_eq!(setup_pass_outcome(false, true), Continue);
    assert_eq!(setup_pass_outcome(true, true), ExitAfterSetup);
}
#[test]
fn setup_pass_outcome_incomplete_cancels_or_fails() {
    assert_eq!(setup_pass_outcome(false, false), Cancelled);
    assert_eq!(setup_pass_outcome(true, false), SetupIncomplete);
}
#[test]
fn setup_pass_draft_keeps_profile_merge_and_marks_offline_completion() {
    let draft = setup_pass_draft(&crate::config::PeriConfig::default());
    assert!(draft.from_command);
    assert!(draft.offline_completion);
}
#[test]
#[serial_test::serial]
fn restore_timeout_clears_empty_restoring_only_for_matching_session_and_epoch() {
    use super::atoms::{self, ViewModelsSnapshot};
    use crate::kit::tui_render_unit::{TuiRenderUnit, TuiUserBubble};
    let old_active = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_epoch = atoms::BRIDGE_RESET_COUNTER.get();
    let old_restoring = atoms::SESSION_RESTORING.get();
    let old_view = atoms::VIEW_MODELS.state().read().clone();
    atoms::ACTIVE_SESSION_ID.set("restore-session".into());
    atoms::BRIDGE_RESET_COUNTER.set(42);
    *atoms::VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    atoms::SESSION_RESTORING.set(true);
    super::apply_restore_timeout("other-session", 42);
    assert!(atoms::SESSION_RESTORING.get(), "会话不匹配不得清除");
    super::apply_restore_timeout("restore-session", 41);
    assert!(atoms::SESSION_RESTORING.get(), "epoch 不匹配不得清除");
    let mut view = ViewModelsSnapshot::default();
    view.items
        .push_back(TuiRenderUnit::TuiUserBubble(TuiUserBubble::new("x".into())));
    *atoms::VIEW_MODELS.state().write() = view;
    super::apply_restore_timeout("restore-session", 42);
    assert!(atoms::SESSION_RESTORING.get(), "已有视图不得清除");
    *atoms::VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    super::apply_restore_timeout("restore-session", 42);
    assert!(!atoms::SESSION_RESTORING.get(), "匹配且空视图必须清除");
    atoms::ACTIVE_SESSION_ID.set(old_active);
    atoms::BRIDGE_RESET_COUNTER.set(old_epoch);
    atoms::SESSION_RESTORING.set(old_restoring);
    *atoms::VIEW_MODELS.state().write() = old_view;
}
