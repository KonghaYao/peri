//! Frozen MetaHarness state and prompt behavior tests.

// ─── MetaHarness 冻结状态（设计 §2.3）───────────────────────────────────────

use crate::provider::LlmProvider;
use crate::provider::PeriConfig;
use crate::provider::ProfileConfig;
use crate::provider::Profiles;
use crate::session::SessionManager;
use peri_middlewares::prelude::PermissionMode;
use peri_middlewares::prelude::SharedPermissionMode;
use std::collections::HashMap;
use std::sync::Arc;

fn mh_cfg(entries: &[(&str, bool)]) -> HashMap<String, bool> {
    entries.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

fn default_state() -> peri_acp_types::meta_harness::MetaHarnessState {
    peri_acp_types::meta_harness::MetaHarnessState::default()
}

#[test]
fn build_meta_harness_state_empty_config_is_default() {
    let state = super::super::frozen::build_meta_harness_state(None, HashMap::new());
    assert_eq!(state, default_state());
    let state =
        super::super::frozen::build_meta_harness_state(Some(&HashMap::new()), HashMap::new());
    assert_eq!(state, default_state());
}

#[test]
fn build_meta_harness_state_can_disable_built_in_subagents() {
    let state = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("BuiltInSubagents", false)])),
        HashMap::new(),
    );
    assert!(!state.built_in_subagents_enabled);
}

#[test]
fn build_meta_harness_state_defaults_behavior_switches_on() {
    let state = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("01_intro", true)])),
        HashMap::new(),
    );
    assert!(
        state.session_title_enabled,
        "未配置 SessionTitle = 自动标题开启"
    );
    assert!(state.prediction_enabled, "未配置 Prediction = 预测开启");
}

#[test]
fn build_meta_harness_state_honors_behavior_switches() {
    let off = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("SessionTitle", false), ("Prediction", false)])),
        HashMap::new(),
    );
    assert!(!off.session_title_enabled);
    assert!(!off.prediction_enabled);
    assert!(
        off.built_in_subagents_enabled,
        "关闭行为开关不得影响其他策略键"
    );

    let on = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("SessionTitle", true), ("Prediction", true)])),
        HashMap::new(),
    );
    assert!(on.session_title_enabled);
    assert!(on.prediction_enabled);
}

#[test]
fn behavior_switches_do_not_join_middleware_disable_set() {
    let state = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("SessionTitle", false), ("Prediction", false)])),
        HashMap::new(),
    );
    assert!(
        state.disabled_middlewares.is_empty(),
        "行为策略键不是 middleware 槽位，不得进入关闭集"
    );
}

#[test]
fn build_meta_harness_state_section_true_with_doc_enters_overrides() {
    let mut docs = HashMap::new();
    docs.insert("01_intro".to_string(), "custom intro".to_string());
    let state =
        super::super::frozen::build_meta_harness_state(Some(&mh_cfg(&[("01_intro", true)])), docs);
    assert_eq!(
        state.section_overrides.get("01_intro").map(|s| s.as_ref()),
        Some("custom intro")
    );
    assert!(state.disabled_middlewares.is_empty());
}

#[test]
fn build_meta_harness_state_section_true_without_doc_warns_and_ignores() {
    let state = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("01_intro", true)])),
        HashMap::new(),
    );
    assert!(
        state.section_overrides.is_empty(),
        "文档缺失时忽略覆盖（保持内置段落）"
    );
}

#[test]
fn build_meta_harness_state_section_false_does_not_override() {
    let mut docs = HashMap::new();
    docs.insert("01_intro".to_string(), "custom intro".to_string());
    let state =
        super::super::frozen::build_meta_harness_state(Some(&mh_cfg(&[("01_intro", false)])), docs);
    assert!(
        state.section_overrides.is_empty(),
        "section + false = 显式不覆盖，即使文档存在"
    );
}

#[test]
fn build_meta_harness_state_middleware_false_enters_disabled() {
    let state = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("PermissionMiddleware", false)])),
        HashMap::new(),
    );
    assert!(state.disabled_middlewares.contains("PermissionMiddleware"));
    assert!(state.section_overrides.is_empty());
}

#[test]
fn build_meta_harness_state_capability_name_enters_disabled() {
    let state = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("web", false)])),
        HashMap::new(),
    );
    assert!(
        state.disabled_middlewares.contains("web"),
        "v5 能力名必须进入关闭集，运行时再映射到同一能力"
    );
    let restored = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("web", true)])),
        HashMap::new(),
    );
    assert!(restored.disabled_middlewares.is_empty());
}

#[test]
fn build_meta_harness_state_middleware_true_not_disabled() {
    let state = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[("PermissionMiddleware", true)])),
        HashMap::new(),
    );
    assert!(
        state.disabled_middlewares.is_empty(),
        "middleware + true = 显式恢复装配"
    );
}

#[test]
fn build_meta_harness_state_mixed_entries() {
    let mut docs = HashMap::new();
    docs.insert("01_intro".to_string(), "intro".to_string());
    docs.insert("05_using_tools".to_string(), "tools".to_string());
    let state = super::super::frozen::build_meta_harness_state(
        Some(&mh_cfg(&[
            ("01_intro", true),
            ("05_using_tools", false),
            ("web", false),
            ("workspace", true),
        ])),
        docs,
    );
    assert_eq!(state.section_overrides.len(), 1, "仅 true+文档存在 进入");
    assert!(state.section_overrides.contains_key("01_intro"));
    assert!(!state.section_overrides.contains_key("05_using_tools"));
    assert_eq!(state.disabled_middlewares.len(), 1);
    assert!(state.disabled_middlewares.contains("web"));
    assert!(!state.disabled_middlewares.contains("workspace"));
}

/// 集成：build_frozen_data 应用段落覆盖 + middleware 关闭集合到冻结载体；
/// 主 prompt 与 SubAgent 无 workflow prompt 共用同一覆盖。
///
/// J6：覆盖正文是**输入**（MCP 资源读取结果），不再由宿主扫描 `.peri/meta`。
#[tokio::test]
async fn test_build_frozen_data_applies_meta_harness_state() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cwd = tmp.path().to_str().unwrap().to_string();

    let session_resources =
        peri_agent::resources::open_session_resources_with(Some(tmp.path().join("threads.db")))
            .await
            .unwrap();
    let mut peri_config = PeriConfig::default();
    peri_config.config.active_alias = "sonnet".to_string();
    peri_config.config.providers = vec![crate::session::tests::make_provider_config("a", "gpt-4o")];
    peri_config.config.profiles = Profiles {
        sonnet: ProfileConfig {
            provider: "a".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    peri_config.config.meta_harness = Some(mh_cfg(&[
        ("01_intro", true),
        ("05_using_tools", true),
        ("web", false),
    ]));
    // 显式选择 fixture profile：`from_config` 会读 ambient MODEL_PROVIDER/MODEL_TYPE，
    // 环境变量只设一半时解析返回 None，unwrap 会在断言前 panic。
    let provider = LlmProvider::from_config_for_alias(&peri_config, "sonnet").unwrap();
    let config = Arc::new(peri_config);
    let mgr = SessionManager::new(
        session_resources,
        provider,
        Arc::clone(&config),
        SharedPermissionMode::new(PermissionMode::Bypass),
        None,
        None,
        None,
        None,
        Arc::new(peri_middlewares::host_ports::AgentCatalogProvider::new()),
        Vec::new(), // plugin 命令条目（Phase 6 B2；测试无）
    );

    let docs = HashMap::from([
        ("01_intro".to_string(), "CUSTOM-INTRO-BODY".to_string()),
        (
            "05_using_tools".to_string(),
            "CUSTOM-TOOLS-BODY".to_string(),
        ),
    ]);
    let frozen = mgr.build_frozen_data_with_config_and_runtime_and_docs(
        &config,
        &cwd,
        Some(&crate::prompt::PromptRuntimeEnv::detect(&cwd)),
        docs,
        // W4b（F3）：技能快照由内容准入期给定；本用例只覆盖段落覆盖面。
        &[],
        // W5：项目指令同样由内容准入期给定（本用例只覆盖段落覆盖面）。
        &Default::default(),
    );
    let state = frozen.meta_harness();
    assert_eq!(
        state.section_overrides.get("01_intro").map(|s| s.as_ref()),
        Some("CUSTOM-INTRO-BODY"),
        "冻结状态包含段落覆盖"
    );
    assert_eq!(
        state
            .section_overrides
            .get("05_using_tools")
            .map(|s| s.as_ref()),
        Some("CUSTOM-TOOLS-BODY")
    );
    assert!(
        state.disabled_middlewares.contains("web"),
        "冻结状态包含关闭集合"
    );
    // 主 prompt 应用覆盖（SubAgent / fork / workflow agent 直接复用主
    // prompt——子面向字段已随 C5 移除，无独立断言对象）
    assert!(
        frozen.system_prompt().contains("CUSTOM-INTRO-BODY"),
        "主 prompt 应用覆盖"
    );
    // accessor 与 v2_frozen 返回同一状态（单事实源）
    assert_eq!(
        frozen.meta_harness(),
        &frozen.v2_frozen().meta_harness,
        "accessor 与 FrozenContext 字段一致"
    );
}

/// 冻结语义（ARC-FROZEN-001 + J6 零 FS）：已构造的 frozen data 不随磁盘变化；
/// 覆盖正文只来自调用方给定的 docs，宿主从不读取 `.peri/meta`。
#[tokio::test]
async fn test_frozen_data_does_not_reread_meta_docs() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cwd = tmp.path().to_str().unwrap().to_string();
    // 磁盘上放一份不同的正文：它不是事实源，宿主冻结不得读取它（X8 零 FS 兜底）。
    let meta_dir = std::path::Path::new(&cwd).join(".peri").join("meta");
    std::fs::create_dir_all(&meta_dir).unwrap();
    std::fs::write(meta_dir.join("01_intro.md"), "DISK-BODY").unwrap();

    let session_resources =
        peri_agent::resources::open_session_resources_with(Some(tmp.path().join("threads.db")))
            .await
            .unwrap();
    let mut peri_config = PeriConfig::default();
    peri_config.config.active_alias = "sonnet".to_string();
    peri_config.config.providers = vec![crate::session::tests::make_provider_config("a", "gpt-4o")];
    peri_config.config.profiles = Profiles {
        sonnet: ProfileConfig {
            provider: "a".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    peri_config.config.meta_harness = Some(mh_cfg(&[("01_intro", true)]));
    let provider = LlmProvider::from_config_for_alias(&peri_config, "sonnet").unwrap();
    let config = Arc::new(peri_config);
    let mgr = SessionManager::new(
        session_resources,
        provider,
        Arc::clone(&config),
        SharedPermissionMode::new(PermissionMode::Bypass),
        None,
        None,
        None,
        None,
        Arc::new(peri_middlewares::host_ports::AgentCatalogProvider::new()),
        Vec::new(), // plugin 命令条目（Phase 6 B2；测试无）
    );

    let v1 = HashMap::from([("01_intro".to_string(), "V1-BODY".to_string())]);
    let frozen = mgr.build_frozen_data_with_config_and_runtime_and_docs(
        &config,
        &cwd,
        Some(&crate::prompt::PromptRuntimeEnv::detect(&cwd)),
        v1,
        // W4b（F3）：技能快照由内容准入期给定；本用例只覆盖段落覆盖面。
        &[],
        &Default::default(),
    );
    assert!(frozen.system_prompt().contains("V1-BODY"));
    assert!(
        !frozen.system_prompt().contains("DISK-BODY"),
        "宿主冻结不得读取 .peri/meta 磁盘文件"
    );

    // 已构造的 frozen 不因新一轮输入或磁盘变化而变（ARC-FROZEN-001）。
    std::fs::remove_file(meta_dir.join("01_intro.md")).unwrap();
    assert!(
        frozen.system_prompt().contains("V1-BODY"),
        "已冻结的 prompt 不因磁盘变化而变（ARC-FROZEN-001）"
    );
    let v2 = HashMap::from([("01_intro".to_string(), "V2-BODY".to_string())]);
    let frozen2 = mgr.build_frozen_data_with_config_and_runtime_and_docs(
        &config,
        &cwd,
        Some(&crate::prompt::PromptRuntimeEnv::detect(&cwd)),
        v2,
        // W4b（F3）：技能快照由内容准入期给定；本用例只覆盖段落覆盖面。
        &[],
        &Default::default(),
    );
    assert!(
        frozen2.system_prompt().contains("V2-BODY"),
        "新会话（新 build）消费新给定的覆盖正文"
    );
    assert_eq!(
        frozen2
            .meta_harness()
            .section_overrides
            .get("01_intro")
            .map(|s| s.as_ref()),
        Some("V2-BODY")
    );
}

#[test]
fn legacy_switches_freeze_to_their_owner_and_conflicts_only_narrow() {
    for owner in peri_acp_types::builtin_mcp::BUILTIN_V5_CAPABILITIES {
        for keys in [
            vec![(owner.legacy_policy_key, false)],
            vec![(owner.legacy_policy_key, false), (owner.name, true)],
            vec![(owner.legacy_policy_key, true), (owner.name, false)],
        ] {
            let state = super::super::frozen::build_meta_harness_state(
                Some(&mh_cfg(&keys)),
                HashMap::new(),
            );
            assert_eq!(
                state.disabled_middlewares,
                std::collections::HashSet::from([owner.name.to_owned()])
            );
        }
    }
}

/// `coordinator-v1` 冻结策略：开启时 Todo 下线、Board/Coordinator 上链；关闭时反之。
/// 同一份冻结值还必须能被会话发布点投影到 `CoordinatorMode.beta_enabled` 与激活态。
#[tokio::test]
async fn board_beta_flag_freezes_middleware_switches() {
    use peri_acp_types::beta_flags::{BetaFlagOrigin, BetaFlagValue, BetaFlags, COORDINATOR_V1};

    let tmp = tempfile::TempDir::new().unwrap();
    let cwd = tmp.path().to_str().unwrap().to_string();
    let session_resources =
        peri_agent::resources::open_session_resources_with(Some(tmp.path().join("threads.db")))
            .await
            .unwrap();
    let mut peri_config = PeriConfig::default();
    peri_config.config.active_alias = "sonnet".to_string();
    peri_config.config.providers = vec![crate::session::tests::make_provider_config("a", "gpt-4o")];
    peri_config.config.profiles = Profiles {
        sonnet: ProfileConfig {
            provider: "a".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    let provider = LlmProvider::from_config_for_alias(&peri_config, "sonnet").unwrap();
    let config = Arc::new(peri_config);
    let mgr = SessionManager::new(
        session_resources,
        provider,
        Arc::clone(&config),
        SharedPermissionMode::new(PermissionMode::Bypass),
        None,
        None,
        None,
        None,
        Arc::new(peri_middlewares::host_ports::AgentCatalogProvider::new()),
        Vec::new(),
    );

    let flags = |enabled: bool| {
        BetaFlags::from_values([(
            COORDINATOR_V1.to_string(),
            BetaFlagValue {
                enabled,
                origin: BetaFlagOrigin::Global,
            },
        )])
    };
    let build = |enabled: bool| {
        mgr.build_frozen_data_with_deployment_closure(
            &config,
            &cwd,
            None,
            &flags(enabled),
            HashMap::new(),
            &[],
            &Default::default(),
            &Default::default(),
        )
    };

    let off = build(false);
    let disabled = &off.meta_harness().disabled_middlewares;
    assert!(disabled.contains("board"), "{disabled:?}");
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(!disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(!disabled.contains("SubAgentMiddleware"), "{disabled:?}");
    assert!(!crate::session::coordinator_beta_enabled(&off));

    let on = build(true);
    let disabled = &on.meta_harness().disabled_middlewares;
    assert!(!disabled.contains("board"), "{disabled:?}");
    assert!(!disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("TodoMiddleware"), "{disabled:?}");
    assert!(disabled.contains("SubAgentMiddleware"), "{disabled:?}");
    assert!(crate::session::coordinator_beta_enabled(&on));

    // MetaHarness 显式关闭优先：flag 开启也不得把 Coordinator 拉回链上，
    // 且命令面必须同步关闭（不允许“命令可用但中间件不在链上”）。
    let mut explicit_config = (*config).clone();
    explicit_config.config.meta_harness = Some(mh_cfg(&[("CoordinatorMiddleware", false)]));
    let explicit_config = Arc::new(explicit_config);
    let explicitly_closed = mgr.build_frozen_data_with_deployment_closure(
        &explicit_config,
        &cwd,
        None,
        &flags(true),
        HashMap::new(),
        &[],
        &Default::default(),
        &Default::default(),
    );
    let disabled = &explicitly_closed.meta_harness().disabled_middlewares;
    assert!(disabled.contains("CoordinatorMiddleware"), "{disabled:?}");
    assert!(disabled.contains("board"), "{disabled:?}");
    assert!(!disabled.contains("TodoMiddleware"), "{disabled:?}");
    let beta = crate::session::coordinator_beta_enabled(&explicitly_closed);
    assert!(!beta, "显式关闭的槽位必须让模式不激活");

    // Closing transport, discovery, workspace or Board gives the same effective policy.
    for gate in [
        "board",
        "workspace",
        peri_acp_types::meta_harness::ChainSlot::Mcp.name(),
        peri_acp_types::meta_harness::ChainSlot::ToolSearch.name(),
    ] {
        let mut closed_config = (*config).clone();
        closed_config.config.meta_harness = Some(mh_cfg(&[(gate, false)]));
        let closed = mgr.build_frozen_data_with_deployment_closure(
            &Arc::new(closed_config),
            &cwd,
            None,
            &flags(true),
            HashMap::new(),
            &[],
            &Default::default(),
            &Default::default(),
        );
        let disabled = &closed.meta_harness().disabled_middlewares;
        assert!(disabled.contains("board"), "{gate}: {disabled:?}");
        assert!(
            disabled.contains("CoordinatorMiddleware"),
            "{gate}: {disabled:?}"
        );
        assert!(!disabled.contains("TodoMiddleware"), "{gate}: {disabled:?}");
        assert!(!crate::session::board_capability_enabled(&closed));
        assert!(!crate::session::coordinator_beta_enabled(&closed));
    }

    // 会话发布点：beta 值同时写入可用性与激活态；没有用户命令开关。
    let mode_for = |session_id: &str, enabled: bool| {
        mgr.ensure_session(session_id, &cwd);
        mgr.set_coordinator_beta_enabled(session_id, enabled);
        mgr.coordinator_mode_for(session_id)
            .expect("会话已登记，模式句柄应存在")
    };

    let enabled_mode = mode_for(
        "coordinator-beta-enabled",
        crate::session::coordinator_beta_enabled(&on),
    );
    assert!(enabled_mode.beta_enabled());
    assert!(enabled_mode.is_active(), "beta 开启即默认激活");

    let closed_mode = mode_for("coordinator-beta-closed", beta);
    assert!(!closed_mode.beta_enabled());
    assert!(!closed_mode.is_active(), "beta 关闭时不得激活");
}
