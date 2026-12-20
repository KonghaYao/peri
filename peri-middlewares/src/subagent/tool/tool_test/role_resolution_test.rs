//! Loading project definitions while built-in agents are disabled.
use super::{
    make_subagent_tool, make_tool, tool_with_built_ins_disabled, with_agent_catalog, Arc,
    LOCAL_AGENT_FM,
};

#[tokio::test]
async fn agent_definition_without_a_resource_face_reports_a_gap() {
    // W5：Agent 定义只从 MCP 资源面读取；面未装配 ⇒ 明确缺口报告，
    // **不回落磁盘**（X4/J5）。
    let tool = tool_with_built_ins_disabled("/nonexistent");
    let error = tool.load_agent_def("coder").await.unwrap_err();
    assert!(
        error.contains("unavailable"),
        "必须报告面不可用而不是读盘：{error}"
    );
}

#[tokio::test]
async fn build_teams_project_role_loads_with_built_in_agents_disabled() {
    const ROLE: &str = "project-contract-scout";
    let dir = tempfile::tempdir().unwrap();
    let roles = dir.path().join(".claude/agents");
    std::fs::create_dir_all(&roles).unwrap();
    std::fs::write(
        roles.join("project-contract-scout.md"),
        "---\nname: project-contract-scout\ndescription: Project contract scout\nmodel: inherit\ntools: [Read, Grep, Glob]\n---\nRead the scoped project sources.\n",
    )
    .unwrap();
    let fixture = crate::mcp::agent_face_fixture::AgentFaceFixture::connect(dir.path()).await;
    let catalog = fixture.registry.local_catalog(false);
    let entry = catalog.iter().find(|entry| entry.id == ROLE).unwrap();
    assert_eq!(entry.uri, "agent://project/project-contract-scout/agent.md");
    assert!(!entry.can_mutate);
    let cwd = dir.path().to_str().unwrap();
    let mut tool = tool_with_built_ins_disabled(cwd)
        .with_mcp_agents(Some(Arc::clone(&fixture.registry)), None);
    tool.parent_tools = Arc::new(
        [
            "Read",
            "Grep",
            "Glob",
            "Write",
            "Bash",
            "mcp__board__task_create",
            "Agent",
        ]
        .into_iter()
        .map(make_tool)
        .collect(),
    );
    let definition = tool.load_agent_def(ROLE).await.unwrap();
    let child = tool
        .build_agent_from_def(&definition, ROLE, cwd, None)
        .await
        .unwrap();
    let names: Vec<_> = child.tools.iter().map(|tool| tool.name()).collect();
    assert_eq!(names, ["Read", "Grep", "Glob"]);
}

#[tokio::test]
async fn built_in_policy_is_enforced_by_the_registry_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    let fixture = crate::mcp::agent_face_fixture::AgentFaceFixture::connect(dir.path()).await;
    let tool = tool_with_built_ins_disabled(cwd)
        .with_mcp_agents(Some(Arc::clone(&fixture.registry)), None);
    for id in ["explorer", "web-researcher"] {
        let error = tool.load_agent_def(id).await.unwrap_err();
        assert!(error.contains("built-in agents are disabled"), "{error}");
        let resumed = tool.load_agent_def_for_resume(id).await.unwrap();
        assert_eq!(resumed.frontmatter.name, "explorer");
    }
    let suggestions = tool.agent_error_with_suggestions("Error", Some("explor"));
    assert!(!suggestions.contains("explorer"), "{suggestions}");
}

#[test]
fn agent_suggestions_come_from_the_registry_catalog() {
    use peri_acp_types::workspace_resources::ResourceScope;
    let tool = with_agent_catalog(
        make_subagent_tool(Vec::new()),
        &[(ResourceScope::Project, "local-agent", LOCAL_AGENT_FM)],
    );
    let error = "Error: cannot find agent definition 'local'";
    let with_suggestion = tool.agent_error_with_suggestions(error, Some("local"));
    assert!(with_suggestion.contains("local-agent"), "{with_suggestion}");

    // 无资源面 ⇒ 无候选，错误原文返回（不猜、不读盘）。
    let bare = make_subagent_tool(Vec::new());
    assert_eq!(
        bare.agent_error_with_suggestions(error, Some("local")),
        error
    );
}
