//! CLI 输出脱敏：日志/预览/JSON 不得泄漏秘密值。

use peri_acp_types::plugin::McpServerConfig;
use serde_json::{Map, Value, json};

const REDACTED: &str = "<redacted>";

/// 将配置渲染为脱敏 JSON（秘密 env/header 值替换为占位）。
pub fn redact_server_config(config: &McpServerConfig) -> Value {
    let secret_envs: Vec<&str> = config
        .x_registry
        .as_ref()
        .map(|p| {
            p.inputs
                .iter()
                .filter(|i| i.secret)
                .map(|i| i.env.as_str())
                .collect()
        })
        .unwrap_or_default();

    let mut out = Map::new();
    if let Some(command) = &config.command {
        out.insert("command".into(), json!(command));
    }
    if let Some(args) = &config.args {
        out.insert("args".into(), json!(args));
    }
    if let Some(env) = &config.env {
        let mut env_map = Map::new();
        for (k, v) in env {
            let is_secret_key = secret_envs.iter().any(|s| *s == k);
            let value = if is_secret_key {
                // 模板引用可展示；明文秘密一律占位。
                Value::String(redact_template_keeping_refs(v))
            } else if looks_like_secret_value(v) {
                Value::String(REDACTED.into())
            } else {
                Value::String(v.clone())
            };
            env_map.insert(k.clone(), value);
        }
        out.insert("env".into(), Value::Object(env_map));
    }
    if let Some(url) = &config.url {
        out.insert("url".into(), json!(redact_url(url)));
    }
    if let Some(headers) = &config.headers {
        let mut header_map = Map::new();
        for (k, v) in headers {
            let value = if header_is_sensitive(k) || looks_like_secret_value(v) {
                Value::String(redact_template_keeping_refs(v))
            } else {
                Value::String(v.clone())
            };
            header_map.insert(k.clone(), value);
        }
        out.insert("headers".into(), Value::Object(header_map));
    }
    if let Some(disabled) = config.disabled {
        out.insert("disabled".into(), json!(disabled));
    }
    if config.dynamic {
        out.insert("dynamic".into(), json!(true));
    }
    if let Some(defer) = config.defer_loading {
        out.insert("defer_loading".into(), json!(defer));
    }
    if let Some(prov) = &config.x_registry {
        out.insert(
            "x-registry".into(),
            serde_json::to_value(prov).unwrap_or_else(|_| json!({})),
        );
    }
    Value::Object(out)
}

/// 对任意 JSON 树做保守脱敏：Authorization / token / password / secret 键值。
pub fn redact_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if key_is_sensitive(k) {
                    out.insert(k.clone(), Value::String(REDACTED.into()));
                } else {
                    out.insert(k.clone(), redact_json_value(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_json_value).collect()),
        Value::String(s) if looks_like_secret_value(s) => Value::String(REDACTED.into()),
        other => other.clone(),
    }
}

fn key_is_sensitive(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("authorization")
        || lower.contains("api_key")
        || lower.contains("apikey")
}

fn header_is_sensitive(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization") || key_is_sensitive(name)
}

fn looks_like_secret_value(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.starts_with("${") && trimmed.ends_with('}') {
        return false;
    }
    if trimmed.is_empty() {
        return false;
    }
    // 明文 Bearer / 明显非引用密文
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("bearer ") && !lower.contains("${")
}

fn redact_template_keeping_refs(value: &str) -> String {
    // 纯 `${ENV}` 引用原样保留；夹杂明文时只保留引用并替换明文片段。
    let trimmed = value.trim();
    if trimmed.starts_with("${") && trimmed.ends_with('}') && trimmed.matches("${").count() == 1 {
        return trimmed.to_string();
    }
    if !value.contains("${") {
        return REDACTED.to_string();
    }
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let prefix = rest[..start].trim();
        if !prefix.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(REDACTED);
        }
        if let Some(end) = rest[start..].find('}') {
            let refer = &rest[start..start + end + 1];
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(refer);
            rest = &rest[start + end + 1..];
        } else {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(REDACTED);
            return out;
        }
    }
    if !rest.trim().is_empty() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(REDACTED);
    }
    out
}

fn redact_url(url: &str) -> String {
    // scheme://user:pass@host → scheme://<redacted>@host
    if let Some(scheme_end) = url.find("://") {
        let rest = &url[scheme_end + 3..];
        if let Some(at) = rest.find('@') {
            return format!("{}://{}@{}", &url[..scheme_end], REDACTED, &rest[at + 1..]);
        }
    }
    url.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use peri_acp_types::plugin::{
        McpRegistryInputDecl, McpRegistryInstallRef, McpRegistryProvenance,
    };
    use std::collections::HashMap;

    #[test]
    fn redacts_secret_env_and_keeps_refs() {
        let config = McpServerConfig {
            command: Some("npx".into()),
            args: Some(vec!["-y".into(), "@ex/pkg@1.0.0".into()]),
            env: Some(HashMap::from([
                ("SEARCH_TOKEN".into(), "${SEARCH_TOKEN}".into()),
                ("PLAIN".into(), "ok".into()),
            ])),
            url: None,
            headers: None,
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
        };
        let redacted = redact_server_config(&config);
        assert_eq!(redacted["env"]["SEARCH_TOKEN"], "${SEARCH_TOKEN}");
        assert_eq!(redacted["env"]["PLAIN"], "ok");
        assert!(!redacted.to_string().contains("super-secret"));

        let mut leaked = config.clone();
        leaked
            .env
            .as_mut()
            .unwrap()
            .insert("SEARCH_TOKEN".into(), "super-secret".into());
        let redacted_plain = redact_server_config(&leaked);
        assert_eq!(redacted_plain["env"]["SEARCH_TOKEN"], REDACTED);
        assert!(!redacted_plain.to_string().contains("super-secret"));
    }
}
