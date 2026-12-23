use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use parking_lot::RwLock;
use peri_agent::agent::stages::SharedToolMap;
use peri_agent::middleware::capabilities::CatalogState;
use peri_agent::middleware::r#trait::Middleware;
use peri_agent::session::{FrozenContext, Session};
use peri_agent::tools::{BaseTool, ToolContext};

use super::SubAgentMiddleware;
use crate::hooks::types::{HookAction, HookEvent, HookInput, HookType, RegisteredHook};

struct ReasonCatalog {
    tools: SharedToolMap,
}

impl CatalogState for ReasonCatalog {
    fn local_tools(&self) -> Option<&SharedToolMap> {
        Some(&self.tools)
    }

    fn push_recall(&mut self, _item: String) {}
}

fn middleware(log: &std::path::Path) -> SubAgentMiddleware {
    let hooks = [HookEvent::SubagentStart, HookEvent::SubagentStop]
        .into_iter()
        .map(|event| RegisteredHook {
            hook: HookType::Command {
                command: format!("echo {event:?} >> '{}'", log.display()),
                shell: None,
                timeout: Some(10),
                status_message: None,
                once: true,
                async_run: false,
                async_rewake: false,
                matcher: None,
                condition: None,
            },
            event,
            matcher: None,
            plugin_name: "reason-once".to_string(),
            plugin_id: "reason-once".to_string(),
            plugin_source: None,
            plugin_root: std::env::temp_dir(),
            plugin_data_dir: std::env::temp_dir(),
            plugin_options: HashMap::new(),
        })
        .collect();
    let middleware = SubAgentMiddleware::new(
        Vec::new(),
        None,
        Arc::new(|_| panic!("lifecycle test does not call the model")),
    )
    .with_registered_hooks(hooks);
    middleware.set_parent_session(Session::new(
        Arc::from(std::env::temp_dir().to_str().unwrap()),
        FrozenContext::builder().build(),
        None,
    ));
    middleware
}

async fn reason_lifecycle(middleware: &SubAgentMiddleware, catalog: &mut ReasonCatalog) {
    let before = Arc::clone(catalog.tools.read().get("Agent").unwrap());
    middleware.before_reason_catalog(catalog).await.unwrap();
    let after = Arc::clone(catalog.tools.read().get("Agent").unwrap());
    assert!(!Arc::ptr_eq(&before, &after));
    let tool = middleware.build_tool(std::env::temp_dir().to_str().unwrap());
    let dispatcher = tool.lifecycle_dispatcher().unwrap();
    for event in [HookEvent::SubagentStart, HookEvent::SubagentStop] {
        let input = HookInput::session_start(
            "reason-once",
            "",
            std::env::temp_dir().to_str().unwrap(),
            "startup",
            "opus",
        );
        let action = dispatcher
            .fire_subagent_lifecycle(event, &input, "explorer")
            .await;
        assert!(matches!(action, HookAction::Allow));
    }
}

fn catalog(middleware: &SubAgentMiddleware) -> ReasonCatalog {
    ReasonCatalog {
        tools: Arc::new(RwLock::new(BTreeMap::from([(
            "Agent".to_string(),
            Arc::new(middleware.build_tool(std::env::temp_dir().to_str().unwrap()))
                as Arc<dyn peri_agent::tools::BaseTool>,
        )]))),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn lifecycle_once_survives_reason_catalog_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("lifecycle.log");
    let parent = middleware(&log);
    let mut catalog = catalog(&parent);
    reason_lifecycle(&parent, &mut catalog).await;
    reason_lifecycle(&parent, &mut catalog).await;
    let output = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        output.lines().collect::<Vec<_>>(),
        ["SubagentStart", "SubagentStop"]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn lifecycle_once_is_independent_between_parent_middlewares() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("lifecycle.log");
    let first = middleware(&log);
    let second = middleware(&log);
    reason_lifecycle(&first, &mut catalog(&first)).await;
    reason_lifecycle(&second, &mut catalog(&second)).await;
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 4);
}

struct WorkflowEntry {
    name: &'static str,
    instance: Option<&'static str>,
    visible: bool,
}

#[async_trait::async_trait]
impl BaseTool for WorkflowEntry {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "test Workflow"
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    fn mcp_server_name(&self) -> Option<&str> {
        Some(self.instance.unwrap_or("peri"))
    }
    fn mcp_tool_name(&self) -> Option<&str> {
        Some("Workflow")
    }
    fn builtin_mcp_instance(&self) -> Option<&str> {
        self.instance
    }
    fn visible_to_model(&self) -> bool {
        self.visible
    }
    async fn invoke(
        &self,
        _: serde_json::Value,
        _: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        unreachable!("the route only chooses a prompt")
    }
}

#[tokio::test]
async fn ordinary_route_tracks_live_skill_and_tool_authority() {
    use crate::skills::tools::SkillTool;
    use crate::tool_search::{ExecuteExtraTool, SearchExtraTools, ToolSearchIndex};
    use peri_acp_types::mcp_skills::{mcp_skill_name, HandleToken, McpSkillRegistry};
    use peri_acp_types::skills::{SkillMetadata, SkillOrigin, SkillResource, SkillSource};

    let registry = Arc::new(McpSkillRegistry::new());
    let temp = tempfile::tempdir().unwrap();
    let parent = middleware(&temp.path().join("hooks")).with_mcp_skills(Some(registry.clone()));
    let mut catalog = catalog(&parent);
    let registry_tools: [Arc<dyn BaseTool>; 3] = [
        Arc::new(SkillTool::new(Some(registry.clone()))),
        Arc::new(SearchExtraTools::new(Arc::new(ToolSearchIndex::new()))),
        Arc::new(ExecuteExtraTool::new(Default::default())),
    ];
    for tool in registry_tools {
        catalog.tools.write().insert(tool.name().to_owned(), tool);
    }

    let name = "mcp__peri__Workflow";
    let workflow = |instance, visible| -> Arc<dyn BaseTool> {
        Arc::new(WorkflowEntry {
            name,
            instance,
            visible,
        })
    };
    catalog
        .tools
        .write()
        .insert(name.into(), workflow(Some("peri"), true));
    parent.before_reason_catalog(&mut catalog).await.unwrap();
    assert!(
        parent.prompt_contribution().is_none(),
        "bundled skills disabled or missing"
    );

    let uri = "skill://builtin/ultracode/SKILL.md";
    let entry = SkillMetadata {
        name: mcp_skill_name("peri", "ultracode"),
        aliases: vec![],
        description: "arbitrary retrieval metadata".into(),
        path: Default::default(),
        source: SkillSource::Mcp,
        plugin_name: None,
        origin: Some(SkillOrigin::Mcp {
            server: "peri".into(),
            uri: uri.into(),
        }),
        content: None,
        resources: vec![SkillResource {
            uri: uri.into(),
            digest: peri_mcp_workspace::resources::ultracode_digest().into(),
        }],
        frontmatter: None,
    };
    let handle: HandleToken = Arc::new(());
    registry.mark_discovery_started("peri", handle.clone());
    registry.mark_discovery_completed("peri", handle.clone(), vec![entry.clone()]);
    parent.before_reason_catalog(&mut catalog).await.unwrap();
    assert!(
        parent.prompt_contribution().is_none(),
        "server name and URI cannot confer trust"
    );
    // The prewarmed catalog can finish between the reason hook and model request.
    registry.mark_system_origins(&["peri".into()]);
    let prompt = parent.prompt_contribution().unwrap();
    for expected in [
        "one Agent",
        "dependent roles",
        "SkillTool",
        name,
        "user's chosen method",
        "denied approvals",
    ] {
        assert!(prompt.contains(expected), "{prompt}");
    }

    for missing in ["Agent", "SkillTool", "ToolSearch", "ToolInvoke", name] {
        let tool = catalog.tools.write().remove(missing).unwrap();
        parent.before_reason_catalog(&mut catalog).await.unwrap();
        assert!(parent.prompt_contribution().is_none(), "{missing}");
        catalog.tools.write().insert(missing.into(), tool);
    }
    for lookalike in [workflow(None, true), workflow(Some("peri"), false)] {
        catalog.tools.write().insert(name.into(), lookalike);
        parent.before_reason_catalog(&mut catalog).await.unwrap();
        assert!(parent.prompt_contribution().is_none());
    }
    let legacy = "mcp__workflow__Workflow";
    catalog.tools.write().insert(
        legacy.into(),
        Arc::new(WorkflowEntry {
            name: legacy,
            instance: Some("workflow"),
            visible: true,
        }),
    );
    parent.before_reason_catalog(&mut catalog).await.unwrap();
    assert!(parent.prompt_contribution().unwrap().contains(legacy));
    catalog.tools.write().remove(legacy);

    catalog
        .tools
        .write()
        .insert(name.into(), workflow(Some("peri"), true));
    let mut shadow = entry.clone();
    let project_uri = "skill://project/ultracode/SKILL.md";
    shadow.origin = Some(SkillOrigin::Mcp {
        server: "peri".into(),
        uri: project_uri.into(),
    });
    shadow.resources[0].uri = project_uri.into();
    registry.mark_discovery_completed("peri", handle.clone(), vec![shadow]);
    parent.before_reason_catalog(&mut catalog).await.unwrap();
    assert!(
        parent.prompt_contribution().is_none(),
        "local scope shadows bundled skill"
    );
    let mut changed = entry;
    changed.resources[0].digest = "different revision".into();
    registry.mark_discovery_completed("peri", handle, vec![changed]);
    parent.before_reason_catalog(&mut catalog).await.unwrap();
    assert!(
        parent.prompt_contribution().is_none(),
        "trusted provider with a different skill"
    );
}
