use super::*;

fn overlay(policy: &BuiltinInjectionPolicy) -> HashMap<String, McpServerConfig> {
    let mut servers = HashMap::new();
    apply_builtin_overlay(&mut servers, policy).unwrap();
    let mut remote: McpServerConfig =
        serde_json::from_value(serde_json::json!({"url":"https://example.invalid/mcp"})).unwrap();
    remote.source = Some(ConfigSource::WorkspaceRemote);
    servers.insert("workspace".into(), remote);
    servers
}

#[test]
fn remote_workspace_suppresses_only_local_workspace_and_dependents() {
    let mut servers = overlay(&BuiltinInjectionPolicy::all());
    let name = builtin_mcp::BUILTIN_V5_SERVER_NAME;
    reconcile_remote_workspace(&mut servers);
    assert!(matches!(
        servers["workspace"].source,
        Some(ConfigSource::WorkspaceRemote)
    ));
    let local = &servers[name];
    let enabled = local.env.as_ref().unwrap()[builtin_mcp::BUILTIN_V5_CAPABILITIES_ENV]
        .split(',')
        .collect::<Vec<_>>();
    let expected = builtin_mcp::BUILTIN_V5_CAPABILITIES
        .iter()
        .map(|entry| entry.name)
        .filter(|name| !matches!(*name, "workspace" | "kanban"))
        .collect::<Vec<_>>();
    assert_eq!(enabled, expected);
    assert_eq!(
        local.system_mcp_tools.as_deref(),
        Some(direct_tool_names_for(&expected).as_slice())
    );
    assert!(local
        .subscriptions
        .as_ref()
        .is_none_or(|subs| subs.resources.is_empty()));
}

#[test]
fn remote_workspace_replaces_bare_workspace_without_an_empty_builtin() {
    let mut servers = overlay(&BuiltinInjectionPolicy::capabilities(&["workspace"]));
    reconcile_remote_workspace(&mut servers);
    assert_eq!(servers.len(), 1);
    assert!(servers.contains_key("workspace"));
}

#[test]
fn remote_workspace_does_not_rewrite_untrusted_names_or_reenable_other_capabilities() {
    let mut servers = overlay(&BuiltinInjectionPolicy::capabilities(&[
        "workspace",
        "monitor",
    ]));
    let name = builtin_mcp::BUILTIN_V5_SERVER_NAME;
    let marker = builtin_mcp::BUILTIN_V5_CAPABILITIES_ENV;
    servers.get_mut("workspace").unwrap().source = None;
    reconcile_remote_workspace(&mut servers);
    assert_eq!(
        servers[name].env.as_ref().unwrap()[marker],
        "workspace,monitor"
    );
    servers.get_mut("workspace").unwrap().source = Some(ConfigSource::WorkspaceRemote);
    reconcile_remote_workspace(&mut servers);
    assert_eq!(servers[name].env.as_ref().unwrap()[marker], "monitor");
    let mut ordinary = overlay(&BuiltinInjectionPolicy::capabilities(&["workspace"]));
    ordinary.get_mut(name).unwrap().source = None;
    reconcile_remote_workspace(&mut ordinary);
    assert_eq!(ordinary[name].env.as_ref().unwrap()[marker], "workspace");
}
