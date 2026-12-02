use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::json;

use super::{
    AgentDefinition, AgentPatch, AgentRow, Compaction, ExperimentalPatch, McpConnectionOrigin,
    McpTransport, MultiAgent, PersistedAgentTool, ReasoningEffort, ServiceTier, TextFormat,
    WebSearchContextSize, WebSearchMode,
};
use crate::domain::UpdateField;

fn definition() -> AgentDefinition {
    AgentDefinition::new("gpt-5")
}

#[test]
fn create_params_resolve_the_official_defaults() {
    let value = json!({
        "model": "gpt-5",
        "instructions": null,
        "name": null,
        "metadata": null,
        "tools": null,
        "multi_agent": {"enabled": true},
        "reasoning": null,
        "service_tier": null,
        "text": null,
        "compaction": null,
        "experimental": {}
    });
    let definition = AgentDefinition::deserialize(value)
        .expect("official create shape")
        .normalized();
    assert_eq!(definition.model, "gpt-5");
    assert!(definition.instructions.is_none());
    assert!(definition.name.is_none());
    assert!(definition.metadata.is_empty());
    assert!(definition.tools.is_empty());
    assert_eq!(
        definition.multi_agent,
        MultiAgent {
            enabled: true,
            max_concurrent_subagents: Some(6)
        }
    );
    assert_eq!(definition.reasoning.effort, None);
    assert_eq!(definition.service_tier, ServiceTier::Auto);
    assert_eq!(definition.text.format, TextFormat::Text);
    assert_eq!(
        definition.compaction,
        Compaction {
            asynchronous: false
        }
    );
    assert!(!definition.experimental.time_awareness);
}

#[test]
fn a_disabled_multi_agent_never_keeps_a_maximum() {
    let resolved = MultiAgent {
        enabled: false,
        max_concurrent_subagents: Some(4),
    }
    .normalized();
    assert_eq!(resolved, MultiAgent::disabled());
    let explicit = MultiAgent {
        enabled: true,
        max_concurrent_subagents: Some(3),
    }
    .normalized();
    assert_eq!(explicit.max_concurrent_subagents, Some(3));
}

#[test]
fn tool_params_resolve_to_the_persisted_shape() {
    let value = json!([
        {
            "type": "function",
            "name": "lookup",
            "description": "Look something up",
            "parameters": {"type": "object"}
        },
        {"type": "tool_search"},
        {"type": "programmatic_tool_calling"},
        {
            "type": "mcp",
            "server_label": "deepwiki",
            "transport": {"type": "http", "server_url": "https://mcp.example.test"}
        },
        {"type": "web_search"},
        {"type": "computer_use"},
        {"type": "automations"}
    ]);
    let tools: Vec<PersistedAgentTool> =
        serde_json::from_value(value).expect("official tool params");
    assert_eq!(tools.len(), 7);
    assert_eq!(
        tools
            .iter()
            .map(PersistedAgentTool::kind)
            .collect::<Vec<_>>(),
        [
            "function",
            "tool_search",
            "programmatic_tool_calling",
            "mcp",
            "web_search",
            "computer_use",
            "automations"
        ]
    );
    let PersistedAgentTool::Function(function) = &tools[0] else {
        panic!("function")
    };
    assert!(!function.defer_loading);
    assert!(function.asynchronous.is_none());
    let PersistedAgentTool::ProgrammaticToolCalling { enabled } = &tools[2] else {
        panic!("programmatic")
    };
    assert!(enabled);
    let PersistedAgentTool::Mcp(mcp) = &tools[3] else {
        panic!("mcp")
    };
    assert_eq!(mcp.connection_origin, McpConnectionOrigin::Service);
    assert!(mcp.allowed_tools.is_none());
    assert_eq!(
        mcp.transport,
        McpTransport::Http {
            headers: BTreeMap::new(),
            server_url: "https://mcp.example.test".to_owned()
        }
    );
    let PersistedAgentTool::WebSearch(search) = &tools[4] else {
        panic!("web search")
    };
    assert_eq!(search.mode, WebSearchMode::Live);
    assert_eq!(search.context_size, WebSearchContextSize::Medium);
    let PersistedAgentTool::ComputerUse {
        include_screenshots: false,
    } = &tools[5]
    else {
        panic!("computer use")
    };
    let PersistedAgentTool::Automations = &tools[6] else {
        panic!("automations")
    };
}

#[test]
fn an_unknown_tool_kind_is_rejected_not_ignored() {
    let error = serde_json::from_value::<PersistedAgentTool>(json!({"type": "file_search"}))
        .expect_err("unknown tool kinds must fail");
    assert!(error.to_string().contains("file_search"), "{error}");
}

#[test]
fn update_patches_apply_the_official_tri_state() {
    let mut definition = AgentDefinition {
        instructions: Some("old".into()),
        name: Some("old".into()),
        metadata: BTreeMap::from([("team".to_owned(), "a".to_owned())]),
        tools: vec![PersistedAgentTool::ToolSearch],
        multi_agent: MultiAgent {
            enabled: true,
            max_concurrent_subagents: Some(2),
        },
        reasoning: super::AgentReasoning {
            effort: Some(ReasoningEffort::High),
            summary: None,
        },
        service_tier: ServiceTier::Flex,
        text: super::AgentText::default(),
        compaction: Compaction { asynchronous: true },
        experimental: super::Experimental {
            time_awareness: true,
        },
        ..definition()
    };
    let patch = AgentPatch {
        name: UpdateField::Clear,
        metadata: UpdateField::Clear,
        tools: UpdateField::Clear,
        multi_agent: UpdateField::Clear,
        reasoning: UpdateField::Clear,
        service_tier: UpdateField::Clear,
        compaction: UpdateField::Set(Compaction {
            asynchronous: false,
        }),
        experimental: ExperimentalPatch {
            time_awareness: Some(false),
        },
        updated_at: 99,
        ..AgentPatch::default()
    };
    patch.apply_to(&mut definition);
    assert!(definition.name.is_none());
    assert!(definition.metadata.is_empty());
    assert!(definition.tools.is_empty());
    assert_eq!(definition.multi_agent, MultiAgent::disabled());
    assert_eq!(definition.reasoning, super::AgentReasoning::default());
    assert_eq!(definition.service_tier, ServiceTier::Auto);
    assert!(!definition.compaction.asynchronous);
    assert!(!definition.experimental.time_awareness);
    assert_eq!(definition.instructions.as_deref(), Some("old"));
}

#[test]
fn an_omitted_experimental_key_keeps_its_value() {
    let mut definition = AgentDefinition {
        experimental: super::Experimental {
            time_awareness: true,
        },
        ..definition()
    };
    AgentPatch::default().apply_to(&mut definition);
    assert!(definition.experimental.time_awareness);
}

#[test]
fn the_projection_has_the_official_field_names() {
    let row = AgentRow {
        id: "agent_0190d4a0-0000-7000-8000-000000000001".into(),
        created_at: 10,
        updated_at: 11,
        definition: AgentDefinition {
            model: "gpt-5".into(),
            name: Some("reviewer".into()),
            metadata: BTreeMap::from([("team".into(), "a".into())]),
            multi_agent: MultiAgent {
                enabled: true,
                max_concurrent_subagents: Some(6),
            },
            ..definition()
        },
    };
    let value = serde_json::to_value(row.object()).expect("agent json");
    assert_eq!(value["object"], "agent");
    assert_eq!(value["id"], row.id);
    assert_eq!(value["created_at"], 10);
    assert_eq!(value["updated_at"], 11);
    assert_eq!(value["model"], "gpt-5");
    assert_eq!(value["multi_agent"]["enabled"], true);
    assert_eq!(value["multi_agent"]["max_concurrent_subagents"], 6);
    assert_eq!(value["reasoning"]["effort"], serde_json::Value::Null);
    assert_eq!(value["text"]["format"]["type"], "text");
    assert_eq!(value["text"]["verbosity"], "medium");
    assert_eq!(value["compaction"]["async"], false);
    assert_eq!(value["experimental"]["time_awareness"], false);
    assert!(value["instructions"].is_null());
}
