use super::PeriCaps;

#[test]
fn event_schema_parses_only_integers_and_echoes_only_with_an_event_channel() {
    let parse = |meta: serde_json::Value| PeriCaps::from_client_meta(meta.as_object().unwrap());
    for invalid in [json!("2"), json!(2.0), json!(2.5), json!(null), json!(-2)] {
        let caps = parse(json!({"peri.agentEvent": true, "peri.eventSchema": invalid}));
        assert_eq!(caps.event_schema, None);
        assert!(!caps.to_agent_meta().contains_key("peri.eventSchema"));
    }
    let wrong_version = parse(json!({"peri.agentEvent": true, "peri.eventSchema": 1}));
    assert_eq!(wrong_version.event_schema, Some(1));
    assert!(!wrong_version
        .to_agent_meta()
        .contains_key("peri.eventSchema"));
    let schema_only = parse(json!({"peri.eventSchema": 2}));
    assert_eq!(schema_only.event_schema, Some(2));
    assert!(!schema_only.to_agent_meta().contains_key("peri.eventSchema"));
    let negotiated = parse(json!({"peri.agentActivity": true, "peri.eventSchema": 2}));
    assert_eq!(negotiated.to_agent_meta()["peri.eventSchema"], 2);
    assert_eq!(PeriCaps::all_enabled().event_schema, Some(2));
}

#[test]
fn test_session_workspace_v1_requires_explicit_negotiation() {
    for value in [
        serde_json::json!({}),
        serde_json::json!({"peri.sessionWorkspaceV1":"true"}),
    ] {
        assert!(!PeriCaps::from_client_meta(value.as_object().unwrap()).session_workspace_v1);
    }
    let value = serde_json::json!({"peri.sessionWorkspaceV1":true});
    let caps = PeriCaps::from_client_meta(value.as_object().unwrap());
    assert!(caps.session_workspace_v1);
    assert_eq!(caps.to_agent_meta()["peri.sessionWorkspaceV1"], true);
    assert!(PeriCaps::all_enabled().session_workspace_v1);
}

#[test]
fn test_history_pagination_requires_explicit_negotiation() {
    for value in [
        serde_json::json!({}),
        serde_json::json!({"peri.historyPagination":"true"}),
        serde_json::json!({"peri.historyPagination":false}),
    ] {
        assert!(!PeriCaps::from_client_meta(value.as_object().unwrap()).history_pagination);
    }
    let value = serde_json::json!({"peri.historyPagination":true});
    let caps = PeriCaps::from_client_meta(value.as_object().unwrap());
    assert!(caps.history_pagination);
    assert_eq!(caps.to_agent_meta()["peri.historyPagination"], true);
    assert!(PeriCaps::all_enabled().history_pagination);
}

#[test]
fn test_user_input_queue_cap_is_opt_in_and_echoed() {
    let empty = serde_json::Map::new();
    assert!(
        !PeriCaps::from_client_meta(&empty).user_input_queue,
        "旧客户端默认关闭队列控制"
    );
    let enabled = serde_json::json!({"peri.userInputQueue":true});
    let caps = PeriCaps::from_client_meta(enabled.as_object().unwrap());
    assert!(!caps.user_input_queue_tool_boundary);
    let tui_meta = PeriCaps::all_enabled().to_agent_meta();
    assert_eq!(tui_meta["peri.userInputQueue.toolBoundary"], true);
    assert!(PeriCaps::from_client_meta(&tui_meta).user_input_queue_tool_boundary);
    assert!(caps.user_input_queue, "显式协商后启用");
    assert_eq!(
        caps.to_agent_meta()["peri.userInputQueue"],
        true,
        "服务端回显能力"
    );
    assert!(
        PeriCaps::all_enabled().user_input_queue,
        "内嵌客户端声明消费能力"
    );
}

/// 旧 Host 的 enqueue 拒绝未知字段：子能力必须独立协商并原样回显。
#[test]
fn test_user_input_queue_plugin_selections_is_separately_negotiated() {
    let legacy = json!({"peri.userInputQueue": true});
    let caps = PeriCaps::from_client_meta(legacy.as_object().unwrap());
    assert!(
        !caps.user_input_queue_plugin_selections,
        "仅声明队列不能让客户端发送 pluginSelections"
    );
    assert_eq!(
        caps.to_agent_meta()["peri.userInputQueue.pluginSelections"],
        false,
        "未声明时回显 false，客户端 fail-closed"
    );

    let enabled = json!({
        "peri.userInputQueue": true,
        "peri.userInputQueue.pluginSelections": true,
    });
    let caps = PeriCaps::from_client_meta(enabled.as_object().unwrap());
    assert!(caps.user_input_queue_plugin_selections);
    assert_eq!(
        caps.to_agent_meta()["peri.userInputQueue.pluginSelections"],
        true
    );
    assert!(PeriCaps::all_enabled().user_input_queue_plugin_selections);
}
use crate::command::command_route::UiCommandSpec;
use serde_json::json;

#[test]
fn test_default_all_false() {
    let caps = PeriCaps::default();
    assert!(!caps.token_stats);
    assert!(!caps.skill_names);
    assert!(!caps.replay);
    assert!(!caps.agent_event);
    assert!(!caps.agent_activity);
    assert!(!caps.oauth);
    assert!(!caps.unstable_event);
    assert!(!caps.prediction);
    assert!(!caps.plan_entry_active_form);
    assert!(!caps.rewind);
    assert!(caps.ui_commands.is_empty());
}

#[test]
fn test_from_client_meta_all_true() {
    let meta = json!({
        "peri.tokenStats": true,
        "peri.skillNames": true,
        "peri.replay": true,
        "peri.agentEvent": true,
        "peri.agentActivity": true,
        "peri.oauth": true,
        "peri.unstableEvent": true,
        "peri.prediction": true,
        "peri.planEntryActiveForm": true,
        "peri.rewind": true,
        "peri.hitlPending": true,
        "peri.contextUsage": true,
        "peri.sourceAgentId": true,
    });
    let caps = PeriCaps::from_client_meta(meta.as_object().unwrap());
    assert!(caps.token_stats);
    assert!(caps.skill_names);
    assert!(caps.replay);
    assert!(caps.agent_event);
    assert!(caps.agent_activity);
    assert!(caps.oauth);
    assert!(caps.unstable_event);
    assert!(caps.prediction);
    assert!(caps.plan_entry_active_form);
    assert!(caps.rewind);
    // 已删除的 cap key（peri.hitlPending / peri.contextUsage / peri.sourceAgentId）
    // 不再解析，声明也不生效——仅保留 uiCommands 未声明默认空语义
    // meta 未声明 peri.uiCommands → 默认空（不广播 ui 条目）
    assert!(caps.ui_commands.is_empty());
}

#[test]
fn test_from_client_meta_partial() {
    let meta = json!({
        "peri.tokenStats": true,
        "peri.replay": true,
    });
    let caps = PeriCaps::from_client_meta(meta.as_object().unwrap());
    assert!(caps.token_stats);
    assert!(caps.replay);
    assert!(!caps.skill_names);
}

#[test]
fn test_from_client_meta_empty() {
    let empty = serde_json::Map::new();
    let caps = PeriCaps::from_client_meta(&empty);
    assert_eq!(caps, PeriCaps::default());
}

#[test]
fn test_from_client_meta_unknown_keys_ignored() {
    let meta = json!({
        "peri.tokenStats": true,
        "some.unknown": "ignored",
    });
    let caps = PeriCaps::from_client_meta(meta.as_object().unwrap());
    assert!(caps.token_stats);
    assert!(!caps.replay);
}

#[test]
fn test_to_agent_meta_roundtrip() {
    let caps = PeriCaps {
        token_stats: true,
        skill_names: false,
        replay: true,
        ..Default::default()
    };
    let meta = caps.to_agent_meta();
    let caps2 = PeriCaps::from_client_meta(&meta);
    assert_eq!(caps, caps2);
}

#[test]
fn test_usage_coverage_requires_explicit_negotiation() {
    for value in [
        serde_json::json!({}),
        serde_json::json!({"peri.usageCoverage": "true"}),
        serde_json::json!({"peri.usageCoverage": false}),
    ] {
        assert!(
            !PeriCaps::from_client_meta(value.as_object().unwrap()).usage_coverage,
            "默认关闭：旧客户端不会收到调用收据"
        );
    }
    let value = serde_json::json!({"peri.usageCoverage": true});
    let caps = PeriCaps::from_client_meta(value.as_object().unwrap());
    assert!(caps.usage_coverage);
    assert_eq!(
        caps.to_agent_meta()["peri.usageCoverage"],
        true,
        "服务端回显能力"
    );
    assert!(PeriCaps::all_enabled().usage_coverage);
}

#[test]
fn test_all_enabled() {
    let caps = PeriCaps::all_enabled();
    assert!(caps.token_stats);
    assert!(caps.usage_coverage);
    assert!(caps.skill_names);
    assert!(caps.replay);
    assert!(caps.agent_event);
    assert!(caps.agent_activity);
    assert!(caps.oauth);
    assert!(caps.unstable_event);
    assert!(caps.prediction);
    assert!(caps.plan_entry_active_form);
    assert!(caps.rewind);
    // ui_commands 填默认 11 条明细（数据迁移自 dispatch/commands.rs UI_COMMANDS）
    assert_eq!(caps.ui_commands, super::default_ui_commands());
    assert_eq!(caps.ui_commands.len(), 11);
    let names: Vec<&str> = caps.ui_commands.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "help", "clear", "context", "cost", "mode", "effort", "history", "agents", "rename",
            "lang", "exit",
        ]
    );
    // 默认明细均无参数、无别名
    assert!(caps.ui_commands.iter().all(|s| s.aliases.is_empty()));
    assert!(caps.ui_commands.iter().all(|s| s.args.is_none()));
}

#[test]
fn test_ui_commands_roundtrip() {
    // 未声明 → 空（外部客户端默认不接收界面性命令）
    let caps = PeriCaps::from_client_meta(&serde_json::json!({}).as_object().unwrap().clone());
    assert!(caps.ui_commands.is_empty());
    // 布尔值不能代替显式命令清单。
    let meta = serde_json::json!({ "peri.uiCommands": true });
    let caps = PeriCaps::from_client_meta(meta.as_object().unwrap());
    assert!(caps.ui_commands.is_empty());
    // bool false → 空
    let meta = serde_json::json!({ "peri.uiCommands": false });
    let caps = PeriCaps::from_client_meta(meta.as_object().unwrap());
    assert!(caps.ui_commands.is_empty());
    // 数组 → 解析为明细；回显序列化为数组，往返一致
    let specs = vec![
        UiCommandSpec {
            name: "history".into(),
            aliases: vec!["h".into(), "hist".into()],
            description: "查看历史".into(),
            args: None,
        },
        UiCommandSpec {
            name: "cost".into(),
            description: "Show token usage".into(),
            ..Default::default()
        },
    ];
    let meta = serde_json::json!({ "peri.uiCommands": specs });
    let caps = PeriCaps::from_client_meta(meta.as_object().unwrap());
    assert_eq!(caps.ui_commands, specs);
    let echo = caps.to_agent_meta();
    assert!(
        echo.get("peri.uiCommands")
            .is_some_and(serde_json::Value::is_array),
        "回显的 peri.uiCommands 应为数组"
    );
    let caps2 = PeriCaps::from_client_meta(&echo);
    assert_eq!(caps2, caps);
    // 数组元素缺省字段补默认（name 必填，其余 serde default 兜底）
    let meta = serde_json::json!({ "peri.uiCommands": [{ "name": "lang" }] });
    let caps = PeriCaps::from_client_meta(meta.as_object().unwrap());
    assert_eq!(caps.ui_commands.len(), 1);
    assert_eq!(caps.ui_commands[0].name, "lang");
    assert!(caps.ui_commands[0].aliases.is_empty());
    assert_eq!(caps.ui_commands[0].description, "");
    assert_eq!(caps.ui_commands[0].args, None);
    // 非法数组（元素类型不合法）→ 解析失败按空处理
    let meta = serde_json::json!({ "peri.uiCommands": [123] });
    let caps = PeriCaps::from_client_meta(meta.as_object().unwrap());
    assert!(caps.ui_commands.is_empty());
    // 其他类型 → 按空处理
    let meta = serde_json::json!({ "peri.uiCommands": "help" });
    let caps = PeriCaps::from_client_meta(meta.as_object().unwrap());
    assert!(caps.ui_commands.is_empty());
}

#[test]
fn test_history_window_v1_requires_explicit_negotiation() {
    for value in [
        serde_json::json!({}),
        serde_json::json!({"peri.historyWindowV1": "true"}),
        serde_json::json!({"peri.historyWindowV1": false}),
    ] {
        assert!(
            !PeriCaps::from_client_meta(value.as_object().unwrap()).history_window_v1,
            "only an explicit boolean true negotiates V1: {value}"
        );
    }
    let value = serde_json::json!({"peri.historyWindowV1": true});
    let caps = PeriCaps::from_client_meta(value.as_object().unwrap());
    assert!(caps.history_window_v1);
    assert_eq!(caps.to_agent_meta()["peri.historyWindowV1"], true);
    assert!(PeriCaps::all_enabled().history_window_v1);
}
