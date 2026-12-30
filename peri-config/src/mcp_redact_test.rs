use std::collections::HashMap;

use peri_acp_types::plugin::{
    McpRegistryInputDecl, McpRegistryInstallRef, McpRegistryProvenance, McpServerConfig,
};
use serde_json::json;

use super::{redact_json_value, redact_server_config, redact_text};

fn config() -> McpServerConfig {
    McpServerConfig {
        command: Some("npx".into()),
        args: Some(vec!["-y".into(), "@ex/pkg@1.0.0".into()]),
        env: Some(HashMap::from([
            ("SEARCH_TOKEN".into(), "${SEARCH_TOKEN}".into()),
            ("PLAIN".into(), "ok".into()),
        ])),
        url: Some("https://alice:topsecret@example.com/mcp".into()),
        headers: Some(HashMap::from([
            ("Authorization".into(), "Bearer sk-live-abc".into()),
            ("X-Trace".into(), "visible".into()),
        ])),
        oauth: None,
        disabled: None,
        dynamic: false,
        subscriptions: None,
        events: None,
        defer_loading: None,
        system_mcp: None,
        system_mcp_tools: None,
        system_mcp_timeout: None,
        source: None,
        workspace_path: None,
        allowed_tools: None,
        x_registry: Some(McpRegistryProvenance {
            registry: "https://registry.example.org".into(),
            name: "org.example/search".into(),
            version: "1.0.0".into(),
            install: McpRegistryInstallRef::Npm {
                registry_base_url: "https://npm.example.org/".into(),
                identifier: "@ex/pkg".into(),
                version: "1.0.0".into(),
            },
            inputs: vec![McpRegistryInputDecl {
                env: "SEARCH_TOKEN".into(),
                target: "/env/SEARCH_TOKEN".into(),
                required: true,
                secret: true,
            }],
        }),
    }
}

#[test]
fn redacts_secret_env_header_and_url_userinfo() {
    let redacted = redact_server_config(&config());
    assert_eq!(redacted["env"]["SEARCH_TOKEN"], "${SEARCH_TOKEN}");
    assert_eq!(redacted["env"]["PLAIN"], "ok");
    assert_eq!(redacted["url"], "https://<redacted>@example.com/mcp");
    assert_eq!(redacted["headers"]["Authorization"], "<redacted>");
    assert_eq!(redacted["headers"]["X-Trace"], "visible");
    let rendered = redacted.to_string();
    assert!(!rendered.contains("topsecret"));
    assert!(!rendered.contains("sk-live-abc"));

    let mut leaked = config();
    leaked
        .env
        .as_mut()
        .unwrap()
        .insert("SEARCH_TOKEN".into(), "super-secret".into());
    let redacted_plain = redact_server_config(&leaked);
    assert_eq!(redacted_plain["env"]["SEARCH_TOKEN"], "<redacted>");
    assert!(!redacted_plain.to_string().contains("super-secret"));
}

#[test]
fn redact_text_handles_url_userinfo_key_value_and_bearer() {
    let input = "POST https://alice:topsecret@example.com/mcp?token=tok-123 \
                 Authorization: Bearer sk-live-abc TOKEN=value plain=ok";
    let redacted = redact_text(input);
    assert!(redacted.contains("https://<redacted>@example.com/mcp"));
    assert!(redacted.contains("token=<redacted>"));
    assert!(redacted.contains("Bearer <redacted>"));
    assert!(redacted.contains("TOKEN=<redacted>"));
    assert!(redacted.contains("plain=ok"));
    for secret in [
        "alice",
        "topsecret",
        "tok-123",
        "sk-live-abc",
        "TOKEN=value",
    ] {
        assert!(!redacted.contains(secret), "{secret} leaked: {redacted}");
    }

    let plain = "server started on port 3000";
    assert_eq!(redact_text(plain), plain);
}

#[test]
fn redact_text_truncates_to_400_chars() {
    let input = format!("TOKEN=secret-value {}", "x".repeat(500));
    let redacted = redact_text(&input);
    assert_eq!(redacted.chars().count(), 400);
    assert!(redacted.starts_with("TOKEN=<redacted>"));
    assert!(!redacted.contains("secret-value"));
}

#[test]
fn redact_json_value_redacts_sensitive_keys_and_secret_values() {
    let value = json!({
        "authorization": "Bearer abc",
        "nested": {"apiKey": "plain", "visible": "ok"},
        "list": ["sk-live-abc", "visible"],
        "count": 3
    });
    let redacted = redact_json_value(&value);
    assert_eq!(redacted["authorization"], "<redacted>");
    assert_eq!(redacted["nested"]["apiKey"], "<redacted>");
    assert_eq!(redacted["nested"]["visible"], "ok");
    assert_eq!(redacted["list"][0], "<redacted>");
    assert_eq!(redacted["list"][1], "visible");
    assert_eq!(redacted["count"], 3);
}
