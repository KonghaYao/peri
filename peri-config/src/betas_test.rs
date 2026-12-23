//! `betas` 投影测试：来源层标注与默认 false。

use super::from_merged;
use super::is_known;
use super::BetaFlagOrigin;
use super::HISTORY_V2;
use super::HISTORY_WINDOW_V1;
use super::QUEST_MODE;
use crate::app::PeriConfig;

fn config_with(betas: &[(&str, bool)]) -> PeriConfig {
    let mut config = PeriConfig::default();
    for (id, enabled) in betas {
        config
            .config
            .betas
            .overrides
            .insert((*id).to_string(), *enabled);
    }
    config
}

/// global 独有键（或与 global 同值）标注 Global。
#[test]
fn test_resolve_marks_global_origin() {
    let global = config_with(&[(HISTORY_WINDOW_V1, true)]);
    let flags = super::resolve(&global, &global.clone());
    assert!(flags.is_enabled(HISTORY_WINDOW_V1));
    assert_eq!(
        flags.value(HISTORY_WINDOW_V1).map(|value| value.origin),
        Some(BetaFlagOrigin::Global)
    );
}

/// workspace 覆盖（含显式 false 关闭 global true）标注 Workspace。
#[test]
fn test_resolve_marks_workspace_origin_and_false_override() {
    let global = config_with(&[(HISTORY_WINDOW_V1, true)]);
    let mut merged = global.clone();
    merged.config.betas.set(HISTORY_WINDOW_V1, false);
    let flags = super::resolve(&global, &merged);
    assert!(
        !flags.is_enabled(HISTORY_WINDOW_V1),
        "workspace 显式 false 关闭 global true"
    );
    assert_eq!(
        flags.value(HISTORY_WINDOW_V1).map(|value| value.origin),
        Some(BetaFlagOrigin::Workspace)
    );
}

/// 未配置来源派生空投影：一切按 false。
#[test]
fn test_resolve_without_overrides_is_all_false() {
    let global = PeriConfig::default();
    let flags = super::resolve(&global, &global.clone());
    assert!(flags.is_empty());
    assert!(!flags.is_enabled(HISTORY_WINDOW_V1));
    assert!(flags.value(HISTORY_WINDOW_V1).is_none());
}

/// TUI 本地 beta：默认 false；显式 true 进入投影，且键被 validate 接受。
#[test]
fn test_history_window_v1_beta_defaults_false_and_accepts_override() {
    let default = PeriConfig::default();
    assert!(!super::from_merged(&default).is_enabled(HISTORY_WINDOW_V1));

    let mut enabled = PeriConfig::default();
    enabled.config.betas.set(HISTORY_WINDOW_V1, true);
    enabled.config.betas.validate();
    assert_eq!(enabled.config.betas.get(HISTORY_WINDOW_V1), Some(true));
    assert!(super::from_merged(&enabled).is_enabled(HISTORY_WINDOW_V1));
    assert!(super::is_known(HISTORY_WINDOW_V1));

    let mut disabled = PeriConfig::default();
    disabled.config.betas.set(HISTORY_WINDOW_V1, false);
    disabled.config.betas.validate();
    assert!(!super::from_merged(&disabled).is_enabled(HISTORY_WINDOW_V1));
}

/// History V2 本地 beta：未配置默认关闭，显式 true 才生效。
#[test]
fn test_history_v2_beta_defaults_false_and_accepts_override() {
    let default = PeriConfig::default();
    assert!(!from_merged(&default).is_enabled(HISTORY_V2));
    assert!(is_known(HISTORY_V2));

    let mut enabled = PeriConfig::default();
    enabled.config.betas.set(HISTORY_V2, true);
    enabled.config.betas.validate();
    assert!(from_merged(&enabled).is_enabled(HISTORY_V2));
}

/// Quest beta（注册表登记、TUI 启动消费）：未配置默认关闭，显式 true/false 均被接受并投影。
#[test]
fn test_quest_mode_beta_defaults_false_and_accepts_override() {
    let default = PeriConfig::default();
    assert!(!from_merged(&default).is_enabled(QUEST_MODE));
    assert_eq!(
        peri_acp_types::beta_flags::find(QUEST_MODE).map(|flag| flag.id),
        Some(QUEST_MODE),
        "quest-mode 必须由 ACP 注册表登记，不能只靠本地键定义"
    );
    assert!(is_known(QUEST_MODE));

    let mut enabled = PeriConfig::default();
    enabled.config.betas.set(QUEST_MODE, true);
    enabled.config.betas.validate();
    assert_eq!(enabled.config.betas.get(QUEST_MODE), Some(true));
    assert!(from_merged(&enabled).is_enabled(QUEST_MODE));

    let mut disabled = PeriConfig::default();
    disabled.config.betas.set(QUEST_MODE, false);
    disabled.config.betas.validate();
    assert_eq!(disabled.config.betas.get(QUEST_MODE), Some(false));
    assert!(!from_merged(&disabled).is_enabled(QUEST_MODE));
}

/// Quest beta：workspace 显式 false 覆盖 global true（保留逐 key 覆盖语义）。
#[test]
fn test_quest_mode_workspace_false_overrides_global_true() {
    let global = config_with(&[(QUEST_MODE, true)]);
    let mut merged = global.clone();
    merged.config.betas.set(QUEST_MODE, false);
    let flags = super::resolve(&global, &merged);
    assert!(
        !flags.is_enabled(QUEST_MODE),
        "workspace 显式 false 关闭 global true"
    );
    assert_eq!(
        flags.value(QUEST_MODE).map(|value| value.origin),
        Some(BetaFlagOrigin::Workspace)
    );
}

#[test]
fn from_merged_ignores_retired_keys() {
    assert!(from_merged(&config_with(&[("kanban-v1", true)])).is_empty());
    let merged = config_with(&[("kanban-v1", true), ("coordinator-v1", false)]);
    let flags = from_merged(&merged);
    assert!(!flags.is_enabled(peri_acp_types::beta_flags::COORDINATOR_V1));
    assert_eq!(flags.overrides().count(), 1);
}
