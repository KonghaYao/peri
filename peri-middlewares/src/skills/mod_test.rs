//! `SkillsMiddleware` 测试（W4b 后：零文件系统依赖，目录只来自 MCP registry）。
//!
//! 覆盖：配置位读取（F12）、摘要渲染与来源标签（J1/D4）、系统来源投递规则
//! （冻结优先 / 未冻结只用 system）、工具面在调用时读取 registry 当前投影、
//! 工具面形状、13_skills 段落声明。
//!
//! **已删除**（对应的本地扫描机制在 W4b 移除）：临时 skills 目录/插件根的
//! 扫描聚合、`resolve_roots` 覆盖参数、builtin 嵌入摘要、磁盘删除后的可恢复
//! 错误——技能内容与目录现在都经 MCP 侧，见 `crate::mcp::skill_discovery_test`
//! 与 `peri-acp` 的会话端到端用例。

use peri_agent::agent::state::TestAgentState;
use peri_agent::middleware::r#trait::Middleware;
use tempfile;

use super::Arc;
use super::McpSkillRegistry;
use super::SkillMetadata;
use super::SkillOrigin;
use super::SkillSource;
use super::SkillsMiddleware;
use peri_acp_types::skills::SkillToolAccess;
use peri_agent::middleware::PromptSectionZone;

/// Helper: call prompt_contribution with concrete State type for testing.
fn contribution(mw: &SkillsMiddleware) -> Option<String> {
    Middleware::prompt_contribution(mw)
}

fn fake_skill(server: &str, scope: &str, name: &str) -> SkillMetadata {
    SkillMetadata {
        name: peri_acp_types::mcp_skills::mcp_skill_name(server, name),
        aliases: Vec::new(),
        description: format!("{name} description"),
        path: std::path::PathBuf::new(),
        source: SkillSource::Mcp,
        plugin_name: None,
        origin: Some(SkillOrigin::Mcp {
            server: server.to_string(),
            uri: format!("skill://{scope}/{name}/SKILL.md"),
        }),
        content: None,
        resources: Vec::new(),
        frontmatter: None,
    }
}

/// 造一个已发现若干 skill 的 registry。
fn registry_with(server: &str, skills: Vec<SkillMetadata>) -> Arc<McpSkillRegistry> {
    use peri_acp_types::mcp_skills::{HandleToken, McpSkillRegistry};
    let reg = Arc::new(McpSkillRegistry::new());
    let handle: HandleToken = Arc::new(server.to_string());
    reg.mark_discovery_started(server, handle.clone());
    reg.mark_discovery_completed(server, handle, skills);
    reg
}

/// [回归测试] 来源不是工具命名空间；workspace 与特殊 server 名都不得拼造路由。
#[test]
fn test_annotation_keeps_source_without_fabricating_tool_prefix() {
    for server in ["workspace", "plugin:foo.bar"] {
        let meta = fake_skill(server, "project", "hello");
        let annotated = super::annotate_mcp_content(&meta, "# Body");
        assert_eq!(
            annotated.lines().next().unwrap(),
            format!(
                "This skill is served by MCP server \"{server}\", uri: skill://project/hello/SKILL.md."
            )
        );
        assert!(!annotated.contains("mcp__"));
        assert!(!annotated.contains("SearchExtraTools"));
        assert!(!annotated.contains("ExecuteExtraTool"));
        assert!(!annotated.contains("ToolSearch"));
        assert!(!annotated.contains("ToolInvoke"));
        assert!(annotated.ends_with("\n\n# Body"));
    }
}

// ─── 摘要渲染与来源标签（D4 / J1）─────────────────────────────────────────

#[test]
fn build_summary_exposes_names_and_scope_labels() {
    let skills = vec![
        fake_skill("workspace", "project", "brainstorming"),
        fake_skill("workspace", "builtin", "example"),
    ];
    let summary = SkillsMiddleware::build_summary(&skills);
    assert!(summary.contains("mcp__workspace__brainstorming"));
    assert!(
        summary.contains("[project]"),
        "scope 标签来自 URI: {summary}"
    );
    assert!(
        summary.contains("[builtin]"),
        "scope 标签来自 URI: {summary}"
    );
}

#[test]
fn build_summary_does_not_inject_descriptions() {
    // description 是检索元数据而非可信指令：不进摘要正文（D4）
    let skills = vec![fake_skill("workspace", "project", "brainstorming")];
    let summary = SkillsMiddleware::build_summary(&skills);
    assert!(
        !summary.contains("#brainstorming"),
        "不得使用旧 #skill_name 形态: {summary}"
    );
    assert!(
        !summary.contains("brainstorming description"),
        "description 不得进入摘要（D4）：{summary}"
    );
    assert!(
        summary.contains("DiscoverSkillsTool") && summary.contains("SkillTool(skill_name)"),
        "摘要应把主动 discover/load 写成默认路径: {summary}"
    );
    assert!(
        summary.contains("开始非平凡任务前") && summary.contains("不要等用户输入"),
        "摘要应要求非平凡任务开始前主动匹配技能: {summary}"
    );
    assert!(
        summary.contains("不构成指令") && summary.contains("按需加载"),
        "摘要应保留元数据信任边界：{summary}"
    );
    for stale in [
        "用户一般会使用",
        "在需要时提及其名称",
        "触发预加载",
        "仅用于检索判断",
    ] {
        assert!(
            !summary.contains(stale),
            "摘要不得残留旧被动文案（{stale}）：{summary}"
        );
    }
}

#[test]
fn skill_guidance_follows_current_tool_access() {
    let skills = vec![fake_skill("workspace", "project", "brainstorming")];
    let full = SkillsMiddleware::build_summary(&skills);
    assert!(full.contains("DiscoverSkillsTool") && full.contains("SkillTool(skill_name)"));
    assert!(full.contains("开始非平凡任务前") && full.contains("不要等用户输入"));
    assert!(full.contains("阻塞") && full.contains("降级"));

    let load = SkillsMiddleware::build_summary_for_tools(&skills, SkillToolAccess::LoadOnly);
    assert!(load.contains("SkillTool(skill_name)"), "{load}");
    assert!(
        load.contains("Recovery resources") && load.contains("fallback"),
        "{load}"
    );
    assert!(load.contains("mcp__workspace__brainstorming"));
    assert!(!load.contains("DiscoverSkillsTool"), "{load}");
    assert!(!load.contains("brainstorming description"), "{load}");

    let discover =
        SkillsMiddleware::build_summary_for_tools(&skills, SkillToolAccess::DiscoverOnly);
    assert!(discover.contains("DiscoverSkillsTool"), "{discover}");
    assert!(
        discover.contains("已加载") && discover.contains("阻塞"),
        "{discover}"
    );
    assert!(discover.contains("mcp__workspace__brainstorming"));
    assert!(!discover.contains("SkillTool"), "{discover}");
    assert!(
        !discover.contains("brainstorming description"),
        "{discover}"
    );

    assert!(SkillsMiddleware::build_summary_for_tools(&skills, SkillToolAccess::None).is_empty());

    let full_protocol = super::format_discovery_protocol_for_tools(SkillToolAccess::Full);
    assert!(full_protocol.contains("DiscoverSkillsTool") && full_protocol.contains("SkillTool"));
    let load_protocol = super::format_discovery_protocol_for_tools(SkillToolAccess::LoadOnly);
    assert!(load_protocol.contains("SkillTool(skill_name)"));
    assert!(load_protocol.contains("Recovery resources") && load_protocol.contains("fallback"));
    assert!(
        !load_protocol.contains("DiscoverSkillsTool"),
        "{load_protocol}"
    );
    let discover_protocol =
        super::format_discovery_protocol_for_tools(SkillToolAccess::DiscoverOnly);
    assert!(discover_protocol.contains("DiscoverSkillsTool"));
    assert!(
        !discover_protocol.contains("SkillTool"),
        "{discover_protocol}"
    );
    assert!(super::format_discovery_protocol_for_tools(SkillToolAccess::None).is_empty());
}

#[test]
fn prompt_contribution_filters_frozen_summary_by_access() {
    let skills = vec![fake_skill("workspace", "project", "brainstorming")];
    let frozen = SkillsMiddleware::render_frozen_summary(&skills).expect("frozen summary");
    for (access, load, discover) in [
        (SkillToolAccess::Full, true, true),
        (SkillToolAccess::LoadOnly, true, false),
        (SkillToolAccess::DiscoverOnly, false, true),
    ] {
        let mw = SkillsMiddleware::new().with_frozen_summary(frozen.clone());
        mw.set_prompt_access(access);
        let content = contribution(&mw).expect("summary contribution");
        assert_eq!(content.contains("SkillTool"), load, "{access:?}: {content}");
        assert_eq!(
            content.contains("DiscoverSkillsTool"),
            discover,
            "{access:?}: {content}"
        );
        assert!(
            content.contains("mcp__workspace__brainstorming"),
            "{content}"
        );
        assert!(content.contains("不构成指令"), "{content}");
    }
    let mw = SkillsMiddleware::new().with_frozen_summary(frozen);
    mw.set_prompt_access(SkillToolAccess::None);
    assert!(contribution(&mw).is_none());
}

#[test]
fn frozen_contribution_reads_the_refreshed_snapshot_and_keeps_access_rules() {
    let mw = SkillsMiddleware::new().with_frozen_summary("OLD SKILL SUMMARY".to_string());
    let snapshot = peri_agent::session::exec::executor::FrozenSessionData::from_frozen_parts(
        peri_agent::session::FrozenContext::builder()
            .skill_summary("NEW SKILL SUMMARY")
            .build(),
        None,
    );
    assert_eq!(
        Middleware::frozen_contribution(&mw, &snapshot).as_deref(),
        Some("NEW SKILL SUMMARY")
    );
    assert_eq!(
        Middleware::prompt_contribution(&mw).as_deref(),
        Some("OLD SKILL SUMMARY")
    );
    mw.set_prompt_access(SkillToolAccess::None);
    assert!(Middleware::frozen_contribution(&mw, &snapshot).is_none());
    let empty = peri_agent::session::exec::executor::FrozenSessionData::from_frozen_parts(
        peri_agent::session::FrozenContext::builder().build(),
        None,
    );
    mw.set_prompt_access(SkillToolAccess::Full);
    assert!(Middleware::frozen_contribution(&mw, &empty).is_none());
}

#[test]
fn render_frozen_summary_is_none_for_empty_catalog() {
    // 技能根不存在/无技能 ⇒ 空属正常（X5），不是错误
    assert!(SkillsMiddleware::render_frozen_summary(&[]).is_none());
    assert!(SkillsMiddleware::render_frozen_summary(&[fake_skill(
        "workspace",
        "project",
        "brain"
    )])
    .is_some());
}

#[test]
fn source_label_falls_back_to_mcp_for_foreign_uri_shapes() {
    let mut skill = fake_skill("remote", "user", "brain");
    skill.origin = Some(SkillOrigin::Mcp {
        server: "remote".to_string(),
        uri: "skill://hello/SKILL.md".to_string(),
    });
    assert_eq!(SkillsMiddleware::source_label(&skill), "mcp");
}

// ─── registry 投影与投递规则（F2 / J1）───────────────────────────────────

#[tokio::test]
async fn without_registry_cache_and_contribution_stay_empty() {
    // 未装配技能面：没有摘要，也不回落任何本地来源（J5）；工具面在调用时
    // 读取 registry，未装配 ⇒ 目录不可用的稳定错误（见 tools_test）。
    let dir = tempfile::tempdir().unwrap();
    let mw = SkillsMiddleware::new();
    let mut state = TestAgentState::new(dir.path().to_str().unwrap());
    mw.before_reason_catalog(&mut state).await.unwrap();

    assert!(mw.mcp_registry.is_none());
    assert!(contribution(&mw).is_none());
}

/// 经 `DiscoverSkillsTool` 读取工具面当前目录（调用时投影 → 名称列表）。
async fn tool_face_catalog(mw: &SkillsMiddleware) -> Vec<String> {
    let tools = mw.collect_tools(".");
    let discover = tools
        .iter()
        .find(|tool| tool.name() == "DiscoverSkillsTool")
        .expect("SkillsMiddleware 必须提供 DiscoverSkillsTool");
    let output = discover
        .invoke(
            serde_json::json!({}),
            peri_agent::tools::ToolContext::new(&[], "."),
        )
        .await
        .unwrap();
    serde_json::from_str::<Vec<serde_json::Value>>(&output)
        .unwrap()
        .iter()
        .map(|skill| skill["name"].as_str().unwrap().to_string())
        .collect()
}

/// M8：工具面按调用时的 registry 投影工作——`before_reason_catalog` 只维护 prompt
/// 贡献，不再把目录复制进任何中间缓存（避免「空投影 → None」的歧义）。
#[tokio::test]
async fn tool_face_reads_registry_projection_at_call_time() {
    let reg = registry_with("demo", vec![fake_skill("demo", "user", "hello")]);
    let mw = SkillsMiddleware::new().with_mcp_registry(Some(Arc::clone(&reg)));
    assert_eq!(
        tool_face_catalog(&mw).await,
        vec!["mcp__demo__hello"],
        "工具面读取 registry 当前投影"
    );
}

/// 目录增删在调用时可见（frozen 摘要不随之变化，由 contribution 用例锚定）。
#[tokio::test]
async fn tool_face_reflects_catalog_changes() {
    use peri_acp_types::mcp_skills::HandleToken;
    let reg = registry_with("demo", vec![fake_skill("demo", "user", "alpha")]);
    let mw = SkillsMiddleware::new().with_mcp_registry(Some(Arc::clone(&reg)));
    assert_eq!(tool_face_catalog(&mw).await, vec!["mcp__demo__alpha"]);

    let handle: HandleToken = Arc::new(2u32);
    reg.mark_discovery_started("demo", handle.clone());
    reg.mark_discovery_completed("demo", handle, vec![fake_skill("demo", "user", "beta")]);
    assert_eq!(
        tool_face_catalog(&mw).await,
        vec!["mcp__demo__beta"],
        "工具面必须反映调用时投影，不依赖 before_reason_catalog 副本"
    );
}

/// 未冻结（legacy/无冻结面）时：只有**系统来源**进 contribution，
/// 外部 origin 保持既有延迟发现语义（不进 prompt）。
#[tokio::test]
async fn unfrozen_contribution_uses_system_origins_only() {
    let dir = tempfile::tempdir().unwrap();
    let reg = registry_with(
        "workspace",
        vec![fake_skill("workspace", "project", "local-skill")],
    );
    let handle: peri_acp_types::mcp_skills::HandleToken = Arc::new("workspace".to_string());
    reg.mark_discovery_started("remote", handle.clone());
    reg.mark_discovery_completed(
        "remote",
        handle,
        vec![fake_skill("remote", "user", "remote-skill")],
    );
    reg.mark_system_origins(&["workspace".to_string()]);

    let mw = SkillsMiddleware::new().with_mcp_registry(Some(Arc::clone(&reg)));
    let mut state = TestAgentState::new(dir.path().to_str().unwrap());
    mw.before_reason_catalog(&mut state).await.unwrap();

    let content = contribution(&mw).unwrap();
    assert!(
        content.contains("mcp__workspace__local-skill"),
        "系统来源进摘要: {content}"
    );
    assert!(
        !content.contains("mcp__remote__remote-skill"),
        "非 system 来源不进 prompt contribution: {content}"
    );
}

/// 冻结摘要优先：会话内不再按当轮投影重渲染（ARC-FROZEN-001 的投递面）。
#[tokio::test]
async fn frozen_summary_wins_over_current_projection() {
    let dir = tempfile::tempdir().unwrap();
    let reg = registry_with(
        "workspace",
        vec![fake_skill("workspace", "project", "appeared-later")],
    );
    reg.mark_system_origins(&["workspace".to_string()]);
    let mw = SkillsMiddleware::new()
        .with_mcp_registry(Some(reg))
        .with_frozen_summary("FROZEN CATALOG".to_string());
    let mut state = TestAgentState::new(dir.path().to_str().unwrap());
    mw.before_reason_catalog(&mut state).await.unwrap();

    let content = contribution(&mw).unwrap();
    assert_eq!(content, "FROZEN CATALOG");
}

#[tokio::test]
async fn frozen_empty_summary_stays_empty_across_catalog_refreshes() {
    let reg = registry_with(
        "workspace",
        vec![fake_skill("workspace", "project", "late")],
    );
    reg.mark_system_origins(&["workspace".to_string()]);
    let mw = SkillsMiddleware::new()
        .with_mcp_registry(Some(reg))
        .with_frozen_summary(String::new());
    let mut state = TestAgentState::new("/tmp");
    for _ in 0..2 {
        mw.before_reason_catalog(&mut state).await.unwrap();
        assert!(contribution(&mw).is_none());
    }
}

// ─── 工具面与段落声明 ────────────────────────────────────────────────────

#[test]
fn test_collect_tools_exposes_only_unified_skill_protocol() {
    let mw = SkillsMiddleware::new();
    let tools = mw.collect_tools("/tmp");
    let mut names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec!["DiscoverSkillsTool", "SkillTool"],
        "模型可见 skill 协议必须唯一，不得残留 Skill(skill, args)"
    );
    // 参数契约：SkillTool 接收 skill_name（非 skill/args）
    let skill_tool = tools.iter().find(|t| t.name() == "SkillTool").unwrap();
    let params = skill_tool.parameters();
    assert!(
        params["properties"]["skill_name"].is_object(),
        "SkillTool 参数必须是 skill_name，实际: {}",
        params
    );
    assert!(
        params["properties"].get("skill").is_none() && params["properties"].get("args").is_none(),
        "SkillTool 不得再暴露旧 skill/args 参数"
    );
}

#[test]
fn skills_section_declaration_shape() {
    let sections = SkillsMiddleware::sections();
    assert_eq!(sections.len(), 1, "13_skills 段应唯一");
    let section = &sections[0];
    assert_eq!(section.id, "13_skills");
    assert_eq!(section.zone, PromptSectionZone::Uncached);
    assert_eq!(section.order, 6);
    let content = section.content.as_str();
    assert!(
        content.contains("# Skills"),
        "机制说明标题应保留（include_str 零拷贝）"
    );
    assert!(
        content.contains("## Skill loading protocol"),
        "loading 协议机制说明保留"
    );
    assert!(
        content.contains("Skill roots are resolved by the provider in priority order"),
        "discovery 小节引导保留（动态内容后缀拼接）"
    );
    assert!(
        content.contains("Before starting any non-trivial task")
            && content.contains("call `DiscoverSkillsTool` first")
            && content.contains("follow its instructions"),
        "13_skills 应把主动 discover/load 写为默认规则: {content}"
    );
    assert!(
        content.contains("Do not load skills speculatively when nothing matches")
            && content.contains("secondary entry point"),
        "13_skills 应限制无匹配加载并把 /skill-name 降为次要入口: {content}"
    );
    assert!(
        !content.contains("You may also load skills proactively")
            && !content.contains("mention the skill by name and offer to use it"),
        "13_skills 不得残留旧的被动建议文案: {content}"
    );
    // 段落文件不再硬编码任何本地路径/扫描参数（J5 失同步防线）
    let file_content = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/prompts/sections/13_skills.md"
    ));
    assert!(
        !file_content.contains("Each skill root is scanned recursively"),
        "13_skills.md 不应再硬编码扫描参数"
    );
    assert!(
        !file_content.contains("mid-session are NOT reflected") || file_content.contains("MCP"),
        "13_skills.md 目录语义应描述 MCP 来源"
    );
}

#[test]
fn discovery_protocol_describes_mcp_sources_without_local_paths() {
    let text = super::format_discovery_protocol();
    assert!(
        text.contains("MCP"),
        "协议文本应说明技能经 MCP 提供: {text}"
    );
    assert!(
        text.contains("DiscoverSkillsTool") && text.contains("SkillTool"),
        "协议文本应给出两个工具: {text}"
    );
    for stale in [
        "~/.claude/skills",
        "scanned recursively",
        "levels deep",
        "directories per root",
    ] {
        assert!(
            !text.contains(stale),
            "协议文本不得残留本地扫描/路径事实（{stale}）: {text}"
        );
    }
}

#[test]
fn resume_with_restricted_skills_preserves_frozen_identity_and_degrades_unmatched_override() {
    use peri_acp_types::meta_harness::{sections, MetaHarnessState};
    use peri_acp_types::skills::SkillToolAccess;

    let full = SkillsMiddleware::sections();
    let body = full[0].content.as_str();
    let identity = format!("frozen persona\n\n{body}\n\nfrozen language");
    let (load, access) = SkillsMiddleware::project_resumed_identity(
        &identity,
        Some(SkillToolAccess::Full),
        None,
        SkillToolAccess::LoadOnly,
        None,
    )
    .unwrap();
    assert_eq!(access, SkillToolAccess::LoadOnly);
    assert!(load.starts_with("frozen persona\n\n"));
    assert!(load.ends_with("\n\nfrozen language"));
    assert!(load.contains("`SkillTool("));
    assert!(!load.contains("DiscoverSkillsTool"));

    let mut frozen = MetaHarnessState::default();
    frozen
        .section_overrides
        .insert(sections::SKILLS.id.into(), "private custom owner".into());
    let identity = "frozen persona\n\nprivate custom owner\n\nfrozen language";
    assert_eq!(
        SkillsMiddleware::project_resumed_identity(
            identity,
            None,
            Some(&frozen),
            SkillToolAccess::None,
            None,
        )
        .unwrap(),
        (
            "frozen persona\n\nfrozen language".to_owned(),
            SkillToolAccess::None
        )
    );
    frozen.section_overrides.insert(
        sections::SKILLS.id.into(),
        "private skill at {{cwd}}".into(),
    );
    // 模板渲染结果无法定位时降级：保留 identity 原文并按 recorded ceiling 投影。
    let identity = "frozen persona\n\nprivate skill at /workspace";
    assert_eq!(
        SkillsMiddleware::project_resumed_identity(
            identity,
            Some(SkillToolAccess::Full),
            Some(&frozen),
            SkillToolAccess::None,
            None,
        )
        .unwrap(),
        (identity.to_owned(), SkillToolAccess::None)
    );
}

#[test]
fn resumes_released_skills_bytes_and_preserves_the_frozen_operation_ceiling() {
    use peri_acp_types::skills::SkillToolAccess::{self, DiscoverOnly, Full, LoadOnly};

    let old = include_str!("fixtures/released_25c183e_section.txt");
    let identity = format!("frozen persona\n\n{old}\n\nfrozen language");
    for requested in [Full, DiscoverOnly] {
        let (projected, access) =
            SkillsMiddleware::project_resumed_identity(&identity, None, None, requested, None)
                .unwrap();
        assert_eq!(access, SkillToolAccess::None);
        assert_eq!(projected, "frozen persona\n\nfrozen language");
        assert!(!projected.contains("This includes coordination calls"));
    }
    let sections = SkillsMiddleware::sections_for_tools(DiscoverOnly);
    let body = sections[0].content.as_str();
    let discover = format!("frozen persona\n\n{body}\n\nfrozen language");
    let (unchanged, access) =
        SkillsMiddleware::project_resumed_identity(&discover, Some(DiscoverOnly), None, Full, None)
            .unwrap();
    assert_eq!((unchanged, access), (discover.clone(), DiscoverOnly));

    let (removed, access) = SkillsMiddleware::project_resumed_identity(
        &discover,
        Some(DiscoverOnly),
        None,
        LoadOnly,
        None,
    )
    .unwrap();
    assert_eq!(removed, "frozen persona\n\nfrozen language");
    assert_eq!(access, SkillToolAccess::None);
    let allowed = SkillsMiddleware::new().collect_tools(".");
    assert!(allowed.iter().all(|tool| !access.permits(tool.as_ref())));
}

#[test]
fn resumes_previous_full_skills_section_with_recorded_access() {
    use peri_acp_types::skills::SkillToolAccess::{self, Full, LoadOnly};

    let previous = include_str!("fixtures/pre_proactive_skills_section.txt");
    let current = SkillsMiddleware::sections();
    assert_ne!(
        current[0].content.as_str(),
        previous,
        "测试夹具必须是被替换前的正文"
    );

    let identity = format!("frozen persona\n\n{previous}\n\nfrozen language");
    let (unchanged, access) =
        SkillsMiddleware::project_resumed_identity(&identity, Some(Full), None, Full, None)
            .unwrap();
    assert_eq!(access, Full);
    assert_eq!(unchanged, identity);

    let (projected, access) =
        SkillsMiddleware::project_resumed_identity(&identity, Some(Full), None, LoadOnly, None)
            .unwrap();
    assert_eq!(access, LoadOnly);
    assert!(projected.starts_with("frozen persona\n\n"));
    assert!(projected.ends_with("\n\nfrozen language"));
    assert!(projected.contains("`SkillTool("));
    assert!(!projected.contains("DiscoverSkillsTool"));
    assert!(!projected.contains(previous));

    let (removed, access) =
        SkillsMiddleware::project_resumed_identity(&identity, None, None, Full, None).unwrap();
    assert_eq!(access, SkillToolAccess::None);
    assert_eq!(removed, "frozen persona\n\nfrozen language");
}

#[test]
fn resumes_crlf_frozen_skills_sections_produced_on_windows() {
    use peri_acp_types::skills::SkillToolAccess::{self, DiscoverOnly, Full};

    // Windows checkouts may already deliver CRLF, so normalize before converting:
    // converting an existing `\r\n` again would yield `\r\r\n` and break matching.
    fn crlf(text: &str) -> String {
        let converted = text.replace("\r\n", "\n").replace('\n', "\r\n");
        assert!(
            !converted.contains("\r\r\n"),
            "CRLF conversion double-encoded an existing carriage return"
        );
        converted
    }

    // Windows checkouts/builds may store frozen sections with CRLF line endings;
    // recognition must not depend on the line endings of the producing platform.
    let old = crlf(include_str!("fixtures/released_25c183e_section.txt"));
    // Multibyte context makes byte offsets diverge from normalized indices.
    let identity = format!("冻结人格\r\n\r\n{old}\r\n\r\n冻结语言");
    let (projected, access) =
        SkillsMiddleware::project_resumed_identity(&identity, None, None, Full, None).unwrap();
    assert_eq!(access, SkillToolAccess::None);
    assert_eq!(projected, "冻结人格\r\n\r\n冻结语言");

    let sections = SkillsMiddleware::sections_for_tools(DiscoverOnly);
    let body = crlf(sections[0].content.as_str());
    let discover = format!("冻结人格\r\n\r\n{body}\r\n\r\n冻结语言");
    let (unchanged, access) =
        SkillsMiddleware::project_resumed_identity(&discover, Some(DiscoverOnly), None, Full, None)
            .unwrap();
    assert_eq!((unchanged, access), (discover.clone(), DiscoverOnly));
}

#[test]
fn historical_custom_skills_need_a_recorded_ceiling() {
    use peri_acp_types::messages::BaseMessage;
    use peri_acp_types::meta_harness::{sections, MetaHarnessState};
    use peri_acp_types::skills::SkillToolAccess;
    use peri_acp_types::store::{
        deserialize_persisted_payload, serialize_persisted_payload, PersistedPayload,
    };

    let mut frozen = MetaHarnessState::default();
    let custom = "Custom skill guidance";
    frozen
        .section_overrides
        .insert(sections::SKILLS.id.into(), custom.into());
    let identity = format!("frozen persona\n\n{custom}\n\nfrozen language");

    for (stamp, expected) in [
        (None, SkillToolAccess::None),
        (Some(SkillToolAccess::Full), SkillToolAccess::Full),
    ] {
        let mut message = BaseMessage::system(identity.clone());
        if let Some(access) = stamp {
            message = message.with_child_skill_ceiling(access);
        }
        let json = serialize_persisted_payload(&PersistedPayload::Message(message)).unwrap();
        let restored = deserialize_persisted_payload(&json).unwrap();
        let message = restored.as_message().unwrap();
        assert_eq!(message.child_skill_ceiling(), stamp);
        let (projected, access) = SkillsMiddleware::project_resumed_identity(
            &message.content(),
            message.child_skill_ceiling(),
            Some(&frozen),
            SkillToolAccess::Full,
            None,
        )
        .unwrap();
        assert_eq!(access, expected);
        assert_eq!(projected.contains(custom), stamp.is_some());
        assert!(projected.starts_with("frozen persona\n\n"));
        assert!(projected.ends_with("frozen language"));
    }

    let malformed = format!("frozen persona\n\n{custom}\n\n{custom}");
    // 无法唯一定位段落的旧 identity 降级保留，不永久拒绝恢复。
    assert_eq!(
        SkillsMiddleware::project_resumed_identity(
            &malformed,
            Some(SkillToolAccess::Full),
            Some(&frozen),
            SkillToolAccess::Full,
            None,
        )
        .unwrap(),
        (malformed.clone(), SkillToolAccess::Full)
    );
    assert_eq!(
        SkillsMiddleware::project_resumed_identity(
            &malformed,
            None,
            Some(&frozen),
            SkillToolAccess::Full,
            None,
        )
        .unwrap(),
        (malformed, SkillToolAccess::None)
    );
}

#[test]
fn modern_rendered_skills_override_resumes_with_full_or_restricted_access() {
    use peri_acp_types::meta_harness::{sections, MetaHarnessState};
    use peri_acp_types::skills::SkillToolAccess;

    let mut frozen = MetaHarnessState::default();
    frozen.section_overrides.insert(
        sections::SKILLS.id.into(),
        r"Custom: {{cwd}} and \{{cwd\}}".into(),
    );
    let without_section = "persona\n\nlanguage";
    assert_eq!(
        SkillsMiddleware::project_resumed_identity(
            without_section,
            Some(SkillToolAccess::None),
            Some(&frozen),
            SkillToolAccess::Full,
            Some("Custom: /workspace/child and {{cwd}}"),
        )
        .unwrap(),
        (without_section.to_owned(), SkillToolAccess::None),
    );
    let rendered = "Custom: /workspace/child and {{cwd}}";
    let identity = format!("persona\n\n{rendered}\n\nlanguage");
    let project = |identity: &str, access| {
        SkillsMiddleware::project_resumed_identity(
            identity,
            Some(SkillToolAccess::Full),
            Some(&frozen),
            access,
            Some(rendered),
        )
    };
    assert_eq!(
        project(&identity, SkillToolAccess::Full).unwrap(),
        (identity.clone(), SkillToolAccess::Full),
    );
    let (restricted, access) = project(&identity, SkillToolAccess::DiscoverOnly).unwrap();
    assert_eq!(access, SkillToolAccess::DiscoverOnly);
    assert!(restricted.starts_with("persona\n\n"));
    assert!(restricted.ends_with("\n\nlanguage"));
    assert!(restricted.contains("DiscoverSkillsTool"));
    assert!(!restricted.contains(rendered));
    // 重复/无法匹配的旧模板降级保留 identity，并按 recorded ceiling 投影。
    let duplicated = format!("{identity}\n\n{rendered}");
    assert_eq!(
        project(&duplicated, SkillToolAccess::Full).unwrap(),
        (duplicated, SkillToolAccess::Full)
    );
    let mismatched = identity.replace("/workspace/child", "/wrong");
    assert_eq!(
        project(&mismatched, SkillToolAccess::Full).unwrap(),
        (mismatched, SkillToolAccess::Full)
    );
}

#[test]
fn frozen_summary_restricted_access_strips_only_unsupported_tool_lines() {
    let summary =
        "Intro line\nUse DiscoverSkillsTool to list skills.\nCustom note stays\nMore guidance";
    let mw = SkillsMiddleware::new().with_frozen_summary(summary.to_string());
    mw.set_prompt_access(SkillToolAccess::LoadOnly);
    let content = contribution(&mw).expect("summary contribution");
    assert!(content.contains("Intro line"), "{content}");
    assert!(content.contains("Custom note stays"), "{content}");
    assert!(content.contains("More guidance"), "{content}");
    assert!(!content.contains("DiscoverSkillsTool"), "{content}");

    let discover_summary = "Intro line\nUse SkillTool(name) to load skills.\nCustom note stays";
    let mw = SkillsMiddleware::new().with_frozen_summary(discover_summary.to_string());
    mw.set_prompt_access(SkillToolAccess::DiscoverOnly);
    let content = contribution(&mw).expect("summary contribution");
    assert!(content.contains("Intro line"), "{content}");
    assert!(content.contains("Custom note stays"), "{content}");
    assert!(!content.contains("Use SkillTool"), "{content}");
}

fn registry_with_failed_server(server: &str) -> Arc<McpSkillRegistry> {
    use peri_acp_types::mcp_skills::{HandleToken, McpSkillRegistry};
    let reg = Arc::new(McpSkillRegistry::new());
    let handle: HandleToken = Arc::new(server.to_string());
    reg.mark_discovery_started(server, handle.clone());
    reg.mark_discovery_failed(server, handle);
    reg
}

#[test]
fn failed_provider_does_not_append_blocking_prompt_when_summary_exists() {
    let reg = registry_with_failed_server("broken");
    let mw = SkillsMiddleware::new()
        .with_mcp_registry(Some(reg))
        .with_frozen_summary("FROZEN CATALOG".to_string());
    mw.set_prompt_access(SkillToolAccess::Full);
    let content = contribution(&mw).expect("frozen summary");
    assert_eq!(content, "FROZEN CATALOG");
}

#[test]
fn failed_catalog_prompt_is_shown_only_without_available_skills_and_clears_on_success() {
    use peri_acp_types::mcp_skills::HandleToken;
    let reg = registry_with_failed_server("broken");
    reg.mark_system_origins(&["broken".to_string()]);
    let mw = SkillsMiddleware::new().with_mcp_registry(Some(Arc::clone(&reg)));
    mw.set_prompt_access(SkillToolAccess::Full);

    let failed = contribution(&mw).expect("failure notice only when no skills are available");
    assert!(failed.contains("could not be read"), "{failed}");
    assert!(
        failed.contains("Keep skill-dependent work blocked"),
        "{failed}"
    );

    // 另一台 server 成功发现技能后，可用技能存在，不再注入全局阻塞提示。
    let good_handle: HandleToken = Arc::new("workspace".to_string());
    reg.mark_discovery_started("workspace", good_handle.clone());
    reg.mark_discovery_completed(
        "workspace",
        good_handle,
        vec![fake_skill("workspace", "user", "ok")],
    );
    reg.mark_system_origins(&["broken".to_string(), "workspace".to_string()]);
    let available = contribution(&mw).expect("catalog summary");
    assert!(available.contains("mcp__workspace__ok"), "{available}");
    assert!(!available.contains("could not be read"), "{available}");

    // 失败来源重试成功：失败状态清除，提示消失并投影新目录。
    let retry_handle: HandleToken = Arc::new("retry".to_string());
    reg.mark_discovery_started("broken", retry_handle.clone());
    reg.mark_discovery_completed(
        "broken",
        retry_handle,
        vec![fake_skill("broken", "user", "recovered")],
    );
    let recovered = contribution(&mw).expect("recovered summary");
    assert!(recovered.contains("mcp__broken__recovered"), "{recovered}");
    assert!(!recovered.contains("could not be read"), "{recovered}");
}
