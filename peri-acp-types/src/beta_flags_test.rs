//! `beta_flags` 模块测试：注册表约束与投影语义。

use crate::beta_flags::BetaFlagOrigin;
use crate::beta_flags::BetaFlagValue;
use crate::beta_flags::BetaFlags;
use crate::beta_flags::BETA_FLAGS;

/// id 必须唯一且为 kebab-case（发布后不得改名，settings 键身份）。
///
/// 当前注册表为空：用例保持对新增条目的约束，空清单本身不报错。
#[test]
fn test_registry_ids_are_unique_kebab_case() {
    let mut seen = std::collections::HashSet::new();
    for flag in BETA_FLAGS {
        assert!(
            seen.insert(flag.id),
            "flag id 重复：{}（settings 键身份必须唯一）",
            flag.id
        );
        assert!(!flag.id.is_empty(), "flag id 不得为空");
        assert!(
            flag.id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "flag id 必须是 kebab-case：{}",
            flag.id
        );
        assert!(
            !flag.id.starts_with('-') && !flag.id.ends_with('-'),
            "flag id 不得以 '-' 开头或结尾：{}",
            flag.id
        );
        assert!(
            !flag.description.trim().is_empty(),
            "flag {} 必须有 canonical 描述（面板回退文本）",
            flag.id
        );
    }
}

/// `full-async-tools` 已转正并删除：注册表不再声明该 id，未知 id 按未覆盖处理。
#[test]
fn test_removed_full_async_tools_is_not_registered() {
    assert!(
        BETA_FLAGS.iter().all(|flag| flag.id != "full-async-tools"),
        "full-async-tools 不应再出现在注册表：{BETA_FLAGS:?}"
    );
    assert!(crate::beta_flags::find("full-async-tools").is_none());
}

/// 注册表只保留 `coordinator-v1`；旧 `kanban-v1` 只作为别名解析。
#[test]
fn test_coordinator_v1_registered_and_legacy_alias_resolves() {
    assert_eq!(BETA_FLAGS.len(), 1);
    assert_eq!(BETA_FLAGS[0].id, crate::beta_flags::COORDINATOR_V1);
    assert!(!BETA_FLAGS[0].description.trim().is_empty());
    let legacy = crate::beta_flags::find("kanban-v1").expect("旧 ID 仍可解析");
    assert_eq!(legacy.id, crate::beta_flags::COORDINATOR_V1);
    assert_eq!(
        crate::beta_flags::canonical_id("kanban-v1"),
        Some(crate::beta_flags::COORDINATOR_V1)
    );
    assert_eq!(
        crate::beta_flags::canonical_id("coordinator-v1"),
        Some(crate::beta_flags::COORDINATOR_V1)
    );
    assert!(!BetaFlags::default().is_enabled("coordinator-v1"));
    assert!(!BetaFlags::default().is_enabled("kanban-v1"));
}

#[test]
fn test_from_values_normalizes_legacy_id() {
    let flags = BetaFlags::from_values([(
        "kanban-v1".to_string(),
        BetaFlagValue {
            enabled: true,
            origin: BetaFlagOrigin::Global,
        },
    )]);
    let overrides: Vec<_> = flags.overrides().collect();
    assert_eq!(
        overrides,
        vec![(
            "coordinator-v1",
            BetaFlagValue {
                enabled: true,
                origin: BetaFlagOrigin::Global,
            }
        )]
    );
    assert!(flags.is_enabled("kanban-v1"));
}

#[test]
fn test_new_id_wins_when_both_present() {
    let both = |new_enabled: bool, old_enabled: bool| {
        BetaFlags::from_values([
            (
                "kanban-v1".to_string(),
                BetaFlagValue {
                    enabled: old_enabled,
                    origin: BetaFlagOrigin::Global,
                },
            ),
            (
                "coordinator-v1".to_string(),
                BetaFlagValue {
                    enabled: new_enabled,
                    origin: BetaFlagOrigin::Workspace,
                },
            ),
        ])
    };
    let new_true_old_false = both(true, false);
    assert!(new_true_old_false.is_enabled("coordinator-v1"));
    assert_eq!(new_true_old_false.overrides().count(), 1);

    let new_false_old_true = both(false, true);
    assert!(!new_false_old_true.is_enabled("coordinator-v1"));
    assert_eq!(new_false_old_true.overrides().count(), 1);
}

/// 查找未命中。
#[test]
fn test_find_miss() {
    assert!(crate::beta_flags::find("full-async-tools").is_none());
    assert!(crate::beta_flags::find("not-a-flag").is_none());
    assert!(crate::beta_flags::find("").is_none());
}

/// 未覆盖与未知 id 一律 false（快照缺失/配置面不可用不得意外开启能力）。
#[test]
fn test_uncovered_and_unknown_ids_default_false() {
    let empty = BetaFlags::default();
    assert!(empty.is_empty());
    assert!(!empty.is_enabled("test-flag"));
    assert!(empty.value("test-flag").is_none());

    let flags = BetaFlags::from_values([(
        "test-flag".to_string(),
        BetaFlagValue {
            enabled: false,
            origin: BetaFlagOrigin::Workspace,
        },
    )]);
    assert!(!flags.is_enabled("test-flag"), "显式 false 有效值为 false");
    assert!(
        flags.value("test-flag").is_some(),
        "显式 false 与未覆盖必须可区分（面板显示语义）"
    );
    assert!(!flags.is_enabled("unknown-flag"));
    assert_eq!(flags.enabled().count(), 0);
}

/// 生效条目按 id 稳定顺序列出，并保留来源层。
#[test]
fn test_enabled_entries_report_origin() {
    let flags = BetaFlags::from_values([
        (
            "zz-last".to_string(),
            BetaFlagValue {
                enabled: true,
                origin: BetaFlagOrigin::Workspace,
            },
        ),
        (
            "aa-first".to_string(),
            BetaFlagValue {
                enabled: true,
                origin: BetaFlagOrigin::Global,
            },
        ),
    ]);
    let enabled: Vec<_> = flags.enabled().collect();
    assert_eq!(
        enabled,
        vec![
            ("aa-first", BetaFlagOrigin::Global),
            ("zz-last", BetaFlagOrigin::Workspace)
        ]
    );
    assert!(flags.is_enabled("aa-first"));
}
