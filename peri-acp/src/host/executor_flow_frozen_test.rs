use crate::provider::LlmProvider;
use crate::provider::PeriConfig;
use crate::provider::ProfileConfig;
use crate::provider::Profiles;
use crate::provider::ProviderConfig;
use crate::provider::ProviderModels;
use crate::session::SessionManager;
use peri_acp_types::permission::PermissionMode;
use peri_acp_types::permission::SharedPermissionMode;
use peri_middlewares::host_ports::AgentCatalogProvider;
use serial_test::serial;
use std::sync::Arc;

// ── FrozenSessionData 渲染测试（L5：渲染面留 ACP，经 build_frozen_data）───

/// 构造带 AgentCatalogProvider 的 SessionManager（frozen 渲染输入）。
async fn make_manager(tmp: &tempfile::TempDir) -> SessionManager {
    let session_resources =
        peri_agent::resources::open_session_resources_with(Some(tmp.path().join("threads.db")))
            .await
            .unwrap();
    let mut peri_config = PeriConfig::default();
    peri_config.config.active_alias = "sonnet".to_string();
    peri_config.config.providers = vec![ProviderConfig {
        id: "a".to_string(),
        provider_type: "openai".to_string(),
        api_key: "sk-test".to_string(),
        models: ProviderModels {
            sonnet: "gpt-4o".to_string(),
            ..Default::default()
        },
        ..Default::default()
    }];
    peri_config.config.profiles = Profiles {
        sonnet: ProfileConfig {
            provider: "a".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    SessionManager::new(
        session_resources,
        LlmProvider::from_config(&peri_config).unwrap(),
        Arc::new(peri_config),
        SharedPermissionMode::new(PermissionMode::Bypass),
        None,
        None,
        None,
        None,
        Arc::new(AgentCatalogProvider::new()),
        Vec::new(), // plugin 命令条目（Phase 6 B2；测试无）
    )
}

/// [回归测试] 同一 frozen 输入必须产生字节相同的 system prompt。
///
/// 历史背景（ARC-FROZEN-001）：system prompt 在 session/new 时一次性冻结；
/// 相同会话输入（cwd/language/skill roots/date/permission mode）若因调用方
/// 上下文差异产生不同前缀，会破坏 Anthropic 前缀缓存，并使主 agent 与
/// subagent 看到不一致的策略。本测试固定全部输入，验证
/// `build_frozen_data` 是确定性的。
///
/// `#[serial]`：`build_frozen_data` 扫描用户级 `~/.claude/skills`（HOME），
/// 与 requests_test 的 `#[serial]` 组（B3 用例重定向 HOME）互斥，防止两次
/// build 间读到不同 HOME 快照。
#[tokio::test]
#[serial]
async fn test_frozen_session_data_build_is_deterministic() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mgr = make_manager(&tmp).await;
    let cwd = "/tmp";

    let a = mgr.build_frozen_data(cwd);
    let b = mgr.build_frozen_data(cwd);

    assert_eq!(
        a.system_prompt(),
        b.system_prompt(),
        "相同 frozen 输入两次 build 应产生相同 system prompt"
    );
    assert_eq!(
        a.skill_summary(),
        b.skill_summary(),
        "相同 frozen 输入两次 build 应产生相同 skill 摘要"
    );
}

/// [回归测试] 已冻结的 system prompt 与 skill 摘要不受会话中途磁盘变化影响。
///
/// 历史背景（ARC-FROZEN-001 / 审计 prompt-sections-audit.md P2-11）：skill
/// 摘要与 system prompt 在 session/new 冻结；会话内磁盘 skill 增删不得改变
/// 已冻结产物（冻结是前缀缓存稳定性的有意权衡，不能按需重扫）。
///
/// `#[serial]`：与 requests_test 的 `#[serial]` 组（B3 用例重定向 HOME）
/// 互斥，防止冻结前后两次读取读到不同用户级 skills 快照。
#[tokio::test]
#[serial]
async fn test_frozen_system_prompt_immune_to_disk_changes() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mgr = make_manager(&tmp).await;
    let cwd = tmp.path().to_str().unwrap();

    // 冻结输入：**给定的**技能快照（W4b/F3：快照来自内容准入期的 MCP 侧读取，
    // 构建期不扫盘）。磁盘上的同名技能是反例：内容不同，冻结摘要只认快照。
    let skills_dir_a = tmp.path().join(".claude").join("skills").join("skill-a");
    std::fs::create_dir_all(&skills_dir_a).unwrap();
    std::fs::write(
        skills_dir_a.join("SKILL.md"),
        "---\nname: 'skill-a'\ndescription: 'DISK DESCRIPTION MUST NOT BE USED'\n---\n\nbody",
    )
    .unwrap();
    let snapshot = vec![peri_acp_types::skills::SkillMetadata {
        name: "mcp__workspace__skill-a".to_string(),
        aliases: Vec::new(),
        description: "A test skill".to_string(),
        path: std::path::PathBuf::new(),
        source: peri_acp_types::skills::SkillSource::Mcp,
        plugin_name: None,
        origin: Some(peri_acp_types::skills::SkillOrigin::Mcp {
            server: "workspace".to_string(),
            uri: "skill://project/skill-a/SKILL.md".to_string(),
        }),
        content: None,
        resources: Vec::new(),
        frontmatter: None,
    }];

    let frozen = mgr.build_frozen_data_with_config_and_runtime_and_docs(
        mgr.peri_config(),
        cwd,
        Some(&crate::prompt::PromptRuntimeEnv::detect(cwd)),
        std::collections::HashMap::new(),
        &snapshot,
        &Default::default(),
    );

    let frozen_prompt = frozen.system_prompt().to_string();
    let frozen_summary = frozen.skill_summary().map(|s| s.to_string());
    let summary = frozen_summary.as_deref().unwrap_or_default();
    assert!(
        summary.contains("mcp__workspace__skill-a"),
        "冻结摘要应来自给定快照：{summary}"
    );
    assert!(
        !summary.contains("DISK DESCRIPTION MUST NOT BE USED"),
        "冻结构建不得读盘取 description：{summary}"
    );

    // 会话中途：删除 skill-a，新增 skill-b 与 CLAUDE.md
    std::fs::remove_dir_all(&skills_dir_a).unwrap();
    let skills_dir_b = tmp.path().join(".claude").join("skills").join("skill-b");
    std::fs::create_dir_all(&skills_dir_b).unwrap();
    std::fs::write(
        skills_dir_b.join("SKILL.md"),
        "---\nname: 'skill-b'\ndescription: 'B test skill'\n---\n\nbody",
    )
    .unwrap();
    std::fs::write(tmp.path().join("CLAUDE.md"), "# New CLAUDE.md").unwrap();

    // 已冻结产物不变（不按需重读磁盘）
    assert_eq!(
        frozen.system_prompt(),
        frozen_prompt,
        "已冻结 system prompt 不应受会话中途磁盘变化影响"
    );
    assert_eq!(
        frozen.skill_summary().map(|s| s.to_string()),
        frozen_summary,
        "已冻结 skill 摘要不应随磁盘变化"
    );
}

/// [回归测试] 16_workflow 已整段删除（波 4 演进 C2）：冻结 prompt 恒不
/// 声明 Workflow（ultracode skill 完整承载 WorkflowTool 指引，设计 §3.1.2）；
/// `build_frozen_data` 的 workflow_enabled 参数随 gate 清理删除。
#[tokio::test]
async fn test_frozen_prompt_never_claims_workflow() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mgr = make_manager(&tmp).await;
    let cwd = "/tmp";

    let frozen = mgr.build_frozen_data(cwd);

    assert!(
        !frozen.system_prompt().contains("Workflow Orchestration"),
        "16_workflow 段落已删除：冻结 prompt 不得声明 Workflow"
    );
}

/// [回归测试] H2：子 Agent 的 system 由同一冻结输入按**子链能力事实**重建，
/// 不再是主冻结字节的复制——主链声明而子链不具备的能力（10_hitl /
/// 12_ask_user / 11_subagent）在子面向缺席，基础段与 13_skills 保留。
#[tokio::test]
async fn test_subagent_projection_drops_abilities_the_child_chain_lacks() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mgr = make_manager(&tmp).await;
    let cwd = "/tmp";
    let frozen = mgr.build_frozen_data(cwd);
    let catalog = AgentCatalogProvider::new();

    // 控制组：主冻结 prompt 声明 gated 能力（Permission/HITL/SubAgent 默认装配）
    for claimed in [
        "Human-in-the-Loop (HITL)",
        "AskUserQuestion",
        "# SubAgent Delegation",
    ] {
        assert!(
            frozen.system_prompt().contains(claimed),
            "主链冻结 prompt 应声明 {claimed}"
        );
    }

    // 子链投影（与 ACP `system_builder` 同一收集入口与能力事实）
    let capabilities = peri_acp_types::meta_harness::AssemblyPlan::new(
        &frozen.meta_harness().disabled_middlewares,
        peri_acp_types::meta_harness::ExecutionProfile::Child,
    );
    let collected =
        crate::session::build_collected_sections_for_plan(None, frozen.language(), &capabilities);
    let projected = crate::prompt::PromptTemplate::new(frozen.meta_harness(), &collected).render(
        &crate::prompt::PromptEnv::frozen(cwd, frozen.date(), frozen.runtime_env()),
        &catalog,
    );

    for absent in [
        "Human-in-the-Loop (HITL)",
        "AskUserQuestion",
        "# SubAgent Delegation",
    ] {
        assert!(
            !projected.contains(absent),
            "子链不具备该能力，投影后不得声明 {absent}"
        );
    }
    assert!(projected.contains("# Doing tasks"), "基础段随冻结决策继承");
    assert!(projected.contains("SkillTool"), "13_skills 随子链保留");
    assert_ne!(
        projected,
        frozen.system_prompt(),
        "子面向不是主冻结字节的复制（能力投影必须实际发生）"
    );
}

/// [回归测试] H2：workflow agent 链不装配审批 / 提问 / 子代理持有者
/// （broker: None → `PermissionMiddleware::disabled()`），因此其渲染路径
/// （生产 `system_prompt` 投影 + fallback + agentType builder）必须按
/// **workflow 能力事实**排除 10_hitl / 11_subagent / 12_ask_user，同时保留
/// 基础段与 13_skills（presence-is-the-gate 契约；2026-08-15 拆分后
/// 10_hitl 持有者为 PermissionMiddleware）。
#[tokio::test]
async fn test_workflow_prompt_excludes_hitl_section() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mgr = make_manager(&tmp).await;
    let frozen = mgr.build_frozen_data("/tmp");

    // 主链冻结 prompt 保留 gated 段（Permission/HITL/SubAgent 默认装配）
    assert!(
        frozen.system_prompt().contains("Human-in-the-Loop (HITL)"),
        "主链冻结 prompt 应保留 10_hitl（PermissionMiddleware 默认装配）"
    );
    assert!(
        frozen.system_prompt().contains("AskUserQuestion"),
        "主链冻结 prompt 应保留 12_ask_user（HumanInTheLoop 默认装配）"
    );

    let skills: Arc<dyn peri_acp_types::ports::AgentCatalogPort> =
        Arc::new(AgentCatalogProvider::new());
    let capabilities = crate::host::workflow_agent::workflow_capabilities(
        &frozen.meta_harness().disabled_middlewares,
        false,
        false,
    );

    // 生产路径：workflow agent 的 system prompt 由冻结输入按 workflow 能力投影
    // 重建（不是主冻结字节的复制）。
    let projected = crate::host::workflow_agent::project_workflow_system_prompt(
        &frozen,
        &capabilities,
        skills.as_ref(),
        "/tmp",
    );
    assert!(
        !projected.contains("Human-in-the-Loop (HITL)"),
        "workflow 链审批通道无效：生产 prompt 不得包含 10_hitl"
    );
    assert!(
        !projected.contains("AskUserQuestion"),
        "workflow 链无提问持有者：生产 prompt 不得包含 12_ask_user"
    );
    assert!(
        projected.contains("# Doing tasks"),
        "基础段（03_doing_tasks）随冻结决策继承"
    );
    assert!(
        projected.contains("SkillTool"),
        "13_skills 随 workflow 链 SkillsMiddleware 保留"
    );

    let fallback =
        crate::host::workflow_agent::build_workflow_system_prompt_fallback(Arc::clone(&skills));
    let frozen_view = peri_agent::agent::workflow::WorkflowFrozenView::from_snapshot(&frozen);
    let prompt = fallback(
        &frozen_view,
        "/tmp",
        peri_acp_types::skills::SkillToolAccess::Full,
    );
    assert!(
        !prompt.contains("Human-in-the-Loop (HITL)"),
        "workflow 链无审批 middleware：提示词不得包含 10_hitl"
    );
    assert!(prompt.contains("# Doing tasks"), "fallback 保留基础段");

    // 渲染输入只来自传入的 run 视图（含 MetaHarness 覆盖与 runtime_env）。
    let mut view_with_override = frozen_view.clone();
    view_with_override.meta_harness.section_overrides.insert(
        "07_runtime".to_owned(),
        Arc::from("VIEW_ONLY_SECTION_MARKER"),
    );
    let with_override = fallback(
        &view_with_override,
        "/tmp",
        peri_acp_types::skills::SkillToolAccess::Full,
    );
    assert!(
        with_override.contains("VIEW_ONLY_SECTION_MARKER"),
        "fallback 必须消费视图内的 MetaHarness 覆盖: {with_override}"
    );

    // agentType builder（workflow 子 agent）同样按能力投影
    let builder =
        crate::host::workflow_agent::build_workflow_agent_prompt_builder(Arc::clone(&skills));
    let agent_prompt = builder(
        None,
        &frozen_view,
        "/tmp",
        peri_acp_types::skills::SkillToolAccess::Full,
    );
    assert!(
        !agent_prompt.contains("Human-in-the-Loop (HITL)"),
        "workflow agentType builder 同样不得包含 10_hitl"
    );

    // 有效模式反证：审批通道有效时不因「执行类型」而删除 10_hitl
    let approval_capabilities = crate::host::workflow_agent::workflow_capabilities(
        &frozen.meta_harness().disabled_middlewares,
        true,
        true,
    );
    let with_approval = crate::host::workflow_agent::project_workflow_system_prompt(
        &frozen,
        &approval_capabilities,
        skills.as_ref(),
        "/tmp",
    );
    assert!(
        with_approval.contains("Human-in-the-Loop (HITL)"),
        "审批通道有效时 workflow prompt 保留 10_hitl（按有效模式而非执行类型判定）"
    );
}

fn rebuild_skill(name: &str) -> peri_acp_types::skills::SkillMetadata {
    peri_acp_types::skills::SkillMetadata {
        name: name.to_string(),
        aliases: Vec::new(),
        description: "fresh summary".to_string(),
        path: std::path::PathBuf::new(),
        source: peri_acp_types::skills::SkillSource::Mcp,
        plugin_name: None,
        origin: Some(peri_acp_types::skills::SkillOrigin::Mcp {
            server: "workspace".to_string(),
            uri: format!("skill://project/{name}/SKILL.md"),
        }),
        content: None,
        resources: Vec::new(),
        frontmatter: None,
    }
}

fn legacy_v1_snapshot(system_prompt: &str) -> crate::session::executor::FrozenSessionData {
    let mut value: serde_json::Value = serde_json::from_str(
        &crate::session::frozen_snapshot::encode_frozen_snapshot(
            &crate::session::executor::FrozenSessionData::from_frozen_parts(
                peri_agent::session::FrozenContext::builder()
                    .system_prompt(system_prompt)
                    .meta_harness(peri_acp_types::meta_harness::MetaHarnessState {
                        enabled_sections: ["persona".to_owned()].into(),
                        section_overrides: [("persona".to_owned(), Arc::from("OLD_PERSONA"))]
                            .into(),
                        ..Default::default()
                    })
                    .build(),
                Some(Arc::from("OLD_LOCAL")),
            ),
        )
        .unwrap(),
    )
    .unwrap();
    value["version"] = serde_json::json!(1);
    value["data"]
        .as_object_mut()
        .unwrap()
        .remove("external_instructions");
    crate::session::frozen_snapshot::decode_frozen_snapshot(&value.to_string()).unwrap()
}

#[tokio::test]
#[serial]
async fn full_compact_rebuild_upgrades_v1_and_preserves_policy() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mgr = make_manager(&tmp).await;
    let old = legacy_v1_snapshot(
        "INTERNAL_BASE\n<agent_instructions>\n  legacy instruction  \n</agent_instructions>",
    );
    assert!(old.v2_frozen().legacy_embedded_instructions);
    let next = mgr
        .rebuild_after_full(
            &old,
            "/tmp/rebuild-cwd",
            Some("zh-CN".to_owned()),
            peri_acp_types::workspace_resources::ProjectInstructionSnapshot {
                main: Some("FRESH_MAIN".to_owned()),
                local: Some("FRESH_LOCAL".to_owned()),
            },
            [("persona".to_owned(), "NEW_PERSONA".to_owned())].into(),
            &[rebuild_skill("fresh-skill")],
        )
        .expect("V1 refresh must produce a V5 snapshot");

    assert_eq!(
        next.v2_frozen().external_instructions.as_deref(),
        Some("  legacy instruction  ")
    );
    assert!(!next.v2_frozen().legacy_embedded_instructions);
    assert!(!next.v2_frozen().legacy_embedded_environment);
    assert_eq!(next.claude_md(), Some("FRESH_MAIN"));
    assert_eq!(next.claude_local_md(), Some("FRESH_LOCAL"));
    assert_eq!(next.language(), Some("zh-CN"));
    assert_eq!(
        next.date(),
        peri_time::calendar_date(
            peri_time::now_wall(),
            peri_time::CalendarConvention::deployment_default()
        )
        .to_string()
    );
    assert!(next.runtime_env().is_some());
    assert!(next
        .skill_summary()
        .unwrap_or_default()
        .contains("fresh-skill"));
    assert_eq!(
        next.meta_harness()
            .section_overrides
            .get("persona")
            .map(AsRef::as_ref),
        Some("NEW_PERSONA")
    );
    assert!(next.meta_harness().enabled_sections.contains("persona"));
    assert_eq!(
        next.v2_frozen().builtin_assembly_mode,
        old.v2_frozen().builtin_assembly_mode
    );
    assert_eq!(next.v2_frozen().beta_flags, old.v2_frozen().beta_flags);
    assert!(next.system_prompt().contains("NEW_PERSONA"));
    assert!(!next.system_prompt().contains("<agent_instructions>"));

    let encoded = crate::session::frozen_snapshot::encode_frozen_snapshot(&next).unwrap();
    let value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(value["version"], 5);
    let restored = crate::session::frozen_snapshot::decode_frozen_snapshot(&encoded).unwrap();
    assert_eq!(
        restored.v2_frozen().external_instructions.as_deref(),
        Some("  legacy instruction  ")
    );
    assert_eq!(restored.claude_local_md(), Some("FRESH_LOCAL"));
}

#[tokio::test]
#[serial]
async fn full_compact_rebuild_keeps_enabled_sections_and_rejects_invalid_snapshots() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mgr = make_manager(&tmp).await;
    let old = legacy_v1_snapshot("BASE<agent_instructions>legacy</agent_instructions>");
    let instructions = peri_acp_types::workspace_resources::ProjectInstructionSnapshot {
        main: Some("MAIN".to_owned()),
        local: None,
    };
    let doc =
        |id: &str, body: &str| std::collections::HashMap::from([(id.to_owned(), body.to_owned())]);
    // 覆盖校验拒绝（空正文）只移除该覆盖并回落内置段，不再使整份刷新失败。
    let degraded = mgr
        .rebuild_after_full(
            &old,
            "/tmp",
            None,
            instructions.clone(),
            doc("persona", ""),
            &[],
        )
        .expect("rejected override must degrade to the builtin section");
    assert!(
        !degraded
            .meta_harness()
            .section_overrides
            .contains_key("persona"),
        "rejected override must not persist into the snapshot"
    );
    assert!(degraded.meta_harness().enabled_sections.contains("persona"));
    assert!(!degraded.system_prompt().is_empty());
    // 不在启用集合内的段落也不得注入。
    assert!(mgr
        .rebuild_after_full(
            &old,
            "/tmp",
            None,
            instructions.clone(),
            doc("07_runtime", "ROLE"),
            &[],
        )
        .is_err());
    // 歧义的 V1 嵌入标记拒绝升级。
    let ambiguous = legacy_v1_snapshot(
        "BASE\n<agent_instructions>a</agent_instructions>\n<agent_instructions>b</agent_instructions>",
    );
    assert!(mgr
        .rebuild_after_full(
            &ambiguous,
            "/tmp",
            None,
            instructions.clone(),
            Default::default(),
            &[]
        )
        .is_err());

    // 显式删除覆盖（docs 中缺席）保留 enabled 键，不回落旧正文。
    let old_v5 = crate::session::executor::FrozenSessionData::from_frozen_parts(
        peri_agent::session::FrozenContext::builder()
            .meta_harness(peri_acp_types::meta_harness::MetaHarnessState {
                enabled_sections: ["persona".to_owned(), "07_runtime".to_owned()].into(),
                section_overrides: [
                    ("persona".to_owned(), Arc::from("OLD_PERSONA")),
                    ("07_runtime".to_owned(), Arc::from("OLD_ROLE")),
                ]
                .into(),
                ..Default::default()
            })
            .build(),
        None,
    );
    let next = mgr
        .rebuild_after_full(&old_v5, "/tmp", None, instructions, Default::default(), &[])
        .unwrap();
    assert!(next.meta_harness().section_overrides.is_empty());
    assert!(next.meta_harness().enabled_sections.contains("persona"));
    assert!(next.meta_harness().enabled_sections.contains("07_runtime"));
    assert!(!next.system_prompt().contains("OLD_PERSONA"));
    assert!(!next.system_prompt().contains("OLD_ROLE"));
}

/// [回归测试] 摘要后的冻结刷新在输入不变时必须保持字节不变，避免打断 provider 前缀缓存。
#[tokio::test]
#[serial]
async fn full_compact_rebuild_keeps_bytes_when_sources_are_unchanged() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mgr = make_manager(&tmp).await;
    let base = crate::session::executor::FrozenSessionData::from_frozen_parts(
        peri_agent::session::FrozenContext::builder()
            .meta_harness(peri_acp_types::meta_harness::MetaHarnessState {
                enabled_sections: ["persona".to_owned()].into(),
                ..Default::default()
            })
            .build(),
        None,
    );
    let instructions = peri_acp_types::workspace_resources::ProjectInstructionSnapshot {
        main: Some("STABLE_MAIN".to_owned()),
        local: Some("STABLE_LOCAL".to_owned()),
    };
    let docs: std::collections::HashMap<String, String> =
        [("persona".to_owned(), "STABLE_PERSONA".to_owned())].into();
    let skills = [rebuild_skill("stable-skill")];
    let first = mgr
        .rebuild_after_full(
            &base,
            "/tmp/frozen-stable",
            Some("zh-CN".to_owned()),
            instructions.clone(),
            docs.clone(),
            &skills,
        )
        .unwrap();
    let second = mgr
        .rebuild_after_full(
            &first,
            "/tmp/frozen-stable",
            Some("zh-CN".to_owned()),
            instructions,
            docs,
            &skills,
        )
        .unwrap();
    assert_eq!(
        crate::session::frozen_snapshot::encode_frozen_snapshot(&first).unwrap(),
        crate::session::frozen_snapshot::encode_frozen_snapshot(&second).unwrap()
    );
}

/// [回归测试] legacy 派生环境重建必须保留刷新句柄，真实 stage 触发后产 V5 并清 legacy 标记。
#[tokio::test]
#[serial]
async fn legacy_stage_refresh_preserves_handle_and_upgrades_to_v5() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = tempfile::TempDir::new().unwrap();
    let mgr = make_manager(&tmp).await;
    for version in [1u64, 2u64] {
        let mut legacy = legacy_v1_snapshot("LEGACY_BASE");
        let mut wire: serde_json::Value = serde_json::from_str(
            &crate::session::frozen_snapshot::encode_frozen_snapshot(&legacy).unwrap(),
        )
        .unwrap();
        wire["version"] = serde_json::json!(version);
        wire["data"]
            .as_object_mut()
            .unwrap()
            .remove("environment_prompt");
        if version == 1 {
            wire["data"]
                .as_object_mut()
                .unwrap()
                .remove("external_instructions");
        }
        legacy =
            crate::session::frozen_snapshot::decode_frozen_snapshot(&wire.to_string()).unwrap();
        assert!(legacy.v2_frozen().legacy_embedded_environment);

        let refreshed = mgr
            .rebuild_after_full(
                &legacy,
                "/tmp/stage-refresh",
                None,
                peri_acp_types::workspace_resources::ProjectInstructionSnapshot {
                    main: Some("STAGE_NEW_MAIN".to_owned()),
                    local: Some("STAGE_NEW_LOCAL".to_owned()),
                },
                [("persona".to_owned(), "STAGE_NEW_PERSONA".to_owned())].into(),
                &[],
            )
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_hook = Arc::clone(&calls);
        let refreshed_for_hook = refreshed.clone();
        legacy.refresh = Some(peri_agent::session::exec::executor::FrozenRefresh(
            Arc::new(move || {
                let calls = Arc::clone(&calls_for_hook);
                let refreshed = refreshed_for_hook.clone();
                Box::pin(async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(refreshed)
                })
            }),
        ));

        let ctx = crate::host::executor_flow_tests::make_session_context(&format!(
            "legacy-stage-refresh-{version}"
        ))
        .await;
        let (out, _) = crate::host::executor_flow_tests::make_stage_build(&ctx)(
            crate::host::executor_flow_tests::make_stage_request(legacy, None),
        )
        .unwrap();
        out.context
            .runtime
            .middleware_chain
            .refresh_frozen_snapshot()
            .await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "stage must keep refresh handle"
        );
        let applied = out.session.effective_frozen_snapshot();
        assert!(!applied.v2_frozen().legacy_embedded_environment);
        assert!(!applied.v2_frozen().legacy_embedded_instructions);
        let encoded = crate::session::frozen_snapshot::encode_frozen_snapshot(&applied).unwrap();
        let value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(value["version"], 5);
        assert_eq!(
            out.session.effective_frozen().claude_md.as_ref(),
            "STAGE_NEW_MAIN"
        );
    }
}
