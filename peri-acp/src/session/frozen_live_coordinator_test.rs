//! restore/fork 的 `coordinator-v1` 按当前配置重判：其余 flag 与部署关闭保持冻结。

use std::collections::HashSet;
use std::sync::Arc;

use peri_acp_types::beta_flags::{BetaFlagOrigin, BetaFlagValue, BetaFlags, COORDINATOR_V1};
use peri_acp_types::meta_harness::MetaHarnessState;

use super::{apply_kanban_flag_policy_to_disabled, apply_live_coordinator_flag};
use crate::session::executor::FrozenSessionData;

const OTHER_FLAG: &str = "history-window-v1";

fn flags(enabled: bool) -> BetaFlags {
    BetaFlags::from_values([(
        COORDINATOR_V1.to_string(),
        BetaFlagValue {
            enabled,
            origin: BetaFlagOrigin::Global,
        },
    )])
}

fn deployment(names: &[&str]) -> HashSet<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

fn frozen_with(coordinator_enabled: bool, disabled: &[&str]) -> FrozenSessionData {
    let mut overrides = std::collections::BTreeMap::new();
    if coordinator_enabled {
        overrides.insert(
            COORDINATOR_V1.to_string(),
            BetaFlagValue {
                enabled: true,
                origin: BetaFlagOrigin::Workspace,
            },
        );
    }
    overrides.insert(
        OTHER_FLAG.to_string(),
        BetaFlagValue {
            enabled: true,
            origin: BetaFlagOrigin::Global,
        },
    );
    let context = peri_agent::session::FrozenContext {
        system_prompt: Arc::from("system"),
        external_instructions: None,
        environment_prompt: None,
        legacy_embedded_environment: false,
        legacy_embedded_instructions: false,
        claude_md: Arc::from(""),
        skill_summary: Arc::from(""),
        date: Arc::from("2026-01-01"),
        language: None,
        meta_harness: MetaHarnessState {
            disabled_middlewares: disabled
                .iter()
                .map(|item| (*item).to_string())
                .collect::<HashSet<_>>(),
            ..MetaHarnessState::default()
        },
        beta_flags: BetaFlags::from_values(overrides),
        builtin_assembly_mode: peri_acp_types::builtin_mcp::BuiltinAssemblyMode::SingleExit,
        runtime_env: Some(peri_acp_types::frozen::FrozenRuntimeEnv {
            platform: "macos".to_string(),
            os_version: "macOS 26.6".to_string(),
            is_git_repo: true,
        }),
    };
    FrozenSessionData::from_frozen_parts(context, None)
}

fn disabled(frozen: &FrozenSessionData) -> &HashSet<String> {
    &frozen.meta_harness().disabled_middlewares
}

#[test]
fn restore_with_live_coordinator_on_enables_kanban_and_disables_todo() {
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let restored =
        apply_live_coordinator_flag(frozen, &flags(true), &HashSet::new(), &HashSet::new());

    assert!(restored.v2_frozen().beta_flags.is_enabled(COORDINATOR_V1));
    assert!(
        restored.v2_frozen().beta_flags.is_enabled(OTHER_FLAG),
        "其他 beta flag 必须保持冻结值"
    );
    let disabled = disabled(&restored);
    assert!(!disabled.contains("kanban"), "{disabled:?}");
    assert!(!disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(crate::session::coordinator_beta_enabled(&restored));
    assert!(crate::session::kanban_capability_enabled(&restored));
}

#[test]
fn restore_with_live_coordinator_off_keeps_ambiguous_todo_close() {
    // 旧值开启且 kanban 可用时策略必然插入 Todo，与显式关闭不可区分；
    // 安全方向是不擅自移除，避免重开显式关闭。
    let frozen = frozen_with(true, &["TodoMiddleware"]);
    let restored =
        apply_live_coordinator_flag(frozen, &flags(false), &HashSet::new(), &HashSet::new());

    assert!(!restored.v2_frozen().beta_flags.is_enabled(COORDINATOR_V1));
    let disabled = disabled(&restored);
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn restore_keeps_other_frozen_flags() {
    let mut frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let mut context = frozen.v2_frozen().clone();
    context.beta_flags = BetaFlags::from_values([
        (
            COORDINATOR_V1.to_string(),
            BetaFlagValue {
                enabled: false,
                origin: BetaFlagOrigin::Global,
            },
        ),
        (
            "history-window-v1".to_string(),
            BetaFlagValue {
                enabled: true,
                origin: BetaFlagOrigin::Workspace,
            },
        ),
    ]);
    frozen = FrozenSessionData::from_frozen_parts(context, None);

    let restored =
        apply_live_coordinator_flag(frozen, &flags(true), &HashSet::new(), &HashSet::new());

    assert!(restored.v2_frozen().beta_flags.is_enabled(COORDINATOR_V1));
    assert!(
        restored
            .v2_frozen()
            .beta_flags
            .is_enabled("history-window-v1"),
        "其他 beta flag 必须保持冻结值"
    );
}

#[test]
fn deployment_closed_kanban_is_not_reopened_by_live_coordinator_on() {
    // 当前部署仅关闭 kanban：旧 off 快照的策略插入项不得把它重新打开。
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let restored = apply_live_coordinator_flag(
        frozen,
        &flags(true),
        &deployment(&["kanban"]),
        &HashSet::new(),
    );

    let disabled = disabled(&restored);
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(!disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn unrelated_capability_close_does_not_suppress_live_coordinator() {
    // 旧快照里的 cron 关闭与 kanban 无关，不得被当成部署关闭 kanban 的证据。
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware", "cron"]);
    let restored =
        apply_live_coordinator_flag(frozen, &flags(true), &HashSet::new(), &HashSet::new());

    let disabled = disabled(&restored);
    assert!(disabled.contains("cron"), "冻结的无能关闭必须保留");
    assert!(!disabled.contains("kanban"), "{disabled:?}");
    assert!(!disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn current_deployment_cron_close_does_not_suppress_live_coordinator() {
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let restored = apply_live_coordinator_flag(
        frozen,
        &flags(true),
        &deployment(&["cron"]),
        &HashSet::new(),
    );

    let disabled = disabled(&restored);
    assert!(disabled.contains("cron"), "{disabled:?}");
    assert!(!disabled.contains("kanban"), "{disabled:?}");
    assert!(!disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn current_explicit_kanban_close_survives_live_coordinator_on() {
    // 当前配置显式 kanban=false 是低成本信号；它必须压过旧 off 快照的 live on。
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let restored = apply_live_coordinator_flag(
        frozen,
        &flags(true),
        &HashSet::new(),
        &deployment(&["kanban"]),
    );

    let disabled = disabled(&restored);
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(!disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn current_explicit_todo_close_survives_live_coordinator_on() {
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let restored = apply_live_coordinator_flag(
        frozen,
        &flags(true),
        &HashSet::new(),
        &deployment(&["TodoMiddleware"]),
    );

    let disabled = disabled(&restored);
    assert!(!disabled.contains("kanban"), "{disabled:?}");
    assert!(!disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn current_explicit_coordinator_close_survives_live_coordinator_on() {
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let restored = apply_live_coordinator_flag(
        frozen,
        &flags(true),
        &HashSet::new(),
        &deployment(&["CoordinatorMiddleware"]),
    );

    let disabled = disabled(&restored);
    assert!(!disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn current_explicit_kanban_close_retains_ambiguous_todo_close() {
    // 当前显式 kanban=false + 旧 on 快照：Todo 来源不明，保留关闭。
    let frozen = frozen_with(true, &["TodoMiddleware"]);
    let restored = apply_live_coordinator_flag(
        frozen,
        &flags(true),
        &HashSet::new(),
        &deployment(&["kanban"]),
    );

    let disabled = disabled(&restored);
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn deployment_closed_kanban_retains_ambiguous_todo_close() {
    // 旧 on 快照（kanban 可用时策略插入 Todo）+ 当前部署关闭 kanban：
    // Todo 关闭与显式关闭不可区分，安全方向是保留；该组合与新建会话不同。
    let frozen = frozen_with(true, &["TodoMiddleware"]);
    let restored = apply_live_coordinator_flag(
        frozen,
        &flags(true),
        &deployment(&["kanban"]),
        &HashSet::new(),
    );

    let disabled = disabled(&restored);
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn deployment_closed_kanban_preserves_explicit_todo_close() {
    // 旧 on 快照且 kanban 已关闭时策略不会插入 Todo：现存 Todo 关闭必为显式。
    let frozen = frozen_with(true, &["kanban", "CoordinatorMiddleware", "TodoMiddleware"]);
    // kanban 已在冻结集内；额外的 cron 关闭迫使重放。
    let restored = apply_live_coordinator_flag(
        frozen,
        &flags(true),
        &deployment(&["kanban", "cron"]),
        &HashSet::new(),
    );

    let disabled = disabled(&restored);
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(disabled.contains("cron"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn disabled_mcp_keeps_kanban_closed_and_coordinator_inactive() {
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware", "McpMiddleware"]);
    let restored =
        apply_live_coordinator_flag(frozen, &flags(true), &HashSet::new(), &HashSet::new());

    let disabled = disabled(&restored);
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(!disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn explicit_remote_snapshot_keeps_kanban_closed() {
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let mut context = frozen.v2_frozen().clone();
    context.runtime_env = None;
    let frozen = FrozenSessionData::from_frozen_parts(context, None);

    let restored =
        apply_live_coordinator_flag(frozen, &flags(true), &HashSet::new(), &HashSet::new());

    let disabled = disabled(&restored);
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}

#[test]
fn legacy_snapshot_without_runtime_env_still_follows_live_coordinator() {
    // V1/V2 旧 blob 缺 `runtime_env`，由 legacy 标志区分，不能当成远端而拒绝开启。
    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let mut context = frozen.v2_frozen().clone();
    context.runtime_env = None;
    context.legacy_embedded_environment = true;
    context.builtin_assembly_mode =
        peri_acp_types::builtin_mcp::BuiltinAssemblyMode::LegacyInstances;
    let frozen = FrozenSessionData::from_frozen_parts(context, None);

    let restored =
        apply_live_coordinator_flag(frozen, &flags(true), &HashSet::new(), &HashSet::new());

    assert!(crate::session::coordinator_beta_enabled(&restored));
    assert!(!disabled(&restored).contains("kanban"));
}

#[test]
fn explicit_todo_close_survives_when_kanban_was_already_closed() {
    // flag on 且 kanban 已关闭时策略不会插入 Todo；现存 Todo 关闭必为显式。
    let frozen = frozen_with(true, &["kanban", "CoordinatorMiddleware", "TodoMiddleware"]);
    let restored =
        apply_live_coordinator_flag(frozen, &flags(false), &HashSet::new(), &HashSet::new());

    let disabled = disabled(&restored);
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
}

#[test]
fn new_session_policy_preserves_explicit_todo_close_when_deployment_closes_kanban() {
    // 新会话首次应用策略时没有旧策略插入项；显式 Todo 关闭不得被撤销。
    let mut disabled: HashSet<String> = ["kanban", "TodoMiddleware"]
        .into_iter()
        .map(str::to_string)
        .collect();
    apply_kanban_flag_policy_to_disabled(&mut disabled, &flags(true));

    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("kanban"), "{disabled:?}");
}

#[test]
fn live_coordinator_restore_then_hidden_child_narrowing_keeps_kanban_only() {
    use peri_acp_types::meta_harness::ChainSlot;

    let frozen = frozen_with(false, &["kanban", "CoordinatorMiddleware"]);
    let restored =
        apply_live_coordinator_flag(frozen, &flags(true), &HashSet::new(), &HashSet::new());
    assert!(crate::session::coordinator_beta_enabled(&restored));

    let child = crate::session::restored_child_context(&restored);
    let disabled = disabled(&child);
    for slot in [
        ChainSlot::Coordinator,
        ChainSlot::SubAgent,
        ChainSlot::AskUser,
        ChainSlot::Goal,
    ] {
        assert!(
            !slot.enabled(disabled),
            "隐藏子线程恢复不得重新获得 {}: {disabled:?}",
            slot.name()
        );
    }
    assert!(!disabled.contains("kanban"), "{disabled:?}");
    assert!(crate::session::kanban_capability_enabled(&child));
    assert!(!crate::session::coordinator_beta_enabled(&child));
}

#[test]
fn explicit_coordinator_close_survives_when_kanban_was_open() {
    // 旧 on 且 kanban 可用时策略插入 Todo；Coordinator 关闭不在策略输出里，必为显式。
    let frozen = frozen_with(true, &["CoordinatorMiddleware", "TodoMiddleware"]);
    // 额外的部署关闭迫使重放，证明策略不会重新打开显式 Coordinator。
    let restored = apply_live_coordinator_flag(
        frozen,
        &flags(true),
        &deployment(&["cron"]),
        &HashSet::new(),
    );

    let disabled = disabled(&restored);
    assert!(!disabled.contains("kanban"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&restored));
}
