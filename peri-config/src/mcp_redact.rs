//! MCP 配置/日志共享脱敏：日志、预览与错误不得泄漏秘密值。

use peri_acp_types::plugin::McpServerConfig;
use serde_json::{json, Map, Value};

const REDACTED: &str = "<redacted>";
const MAX_REDACTED_TEXT_CHARS: usize = 400;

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

/// 对自由文本做脱敏并截断到 400 字符：URL userinfo、`key=value`、Bearer 与疑似秘密值。
pub fn redact_text(text: &str) -> String {
    let with_url = redact_url_userinfo(text);
    let with_bearer = redact_bearer_tokens(&with_url);
    let with_pairs = redact_key_value_pairs(&with_bearer);
    truncate_chars(&with_pairs, MAX_REDACTED_TEXT_CHARS)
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
    let trimmed = value
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == ',' || c == ';');
    if trimmed.starts_with("${") && trimmed.ends_with('}') {
        return false;
    }
    if trimmed.is_empty() || trimmed == REDACTED {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("bearer ") && !lower.contains("${") {
        return true;
    }
    const SECRET_PREFIXES: &[&str] = &[
        "sk-",
        "sk_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxr-",
        "akia",
        "eyj",
    ];
    SECRET_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn is_template_reference(value: &str) -> bool {
    let trimmed = value.trim().trim_matches(|c| c == '"' || c == '\'');
    trimmed.starts_with("${") && trimmed.ends_with('}')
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

fn redact_url_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("://") {
        let (before, after) = rest.split_at(index + 3);
        out.push_str(before);
        let end = after
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']')
            })
            .unwrap_or(after.len());
        let authority = &after[..end];
        let host_end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
        if let Some(at) = authority[..host_end].rfind('@') {
            let userinfo = &authority[..at];
            if !userinfo.is_empty() && userinfo != REDACTED {
                out.push_str(REDACTED);
                out.push_str(&authority[at..]);
                rest = &after[end..];
                continue;
            }
        }
        out.push_str(authority);
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn redact_bearer_tokens(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut search = 0;
    while let Some(relative) = lower[search..].find("bearer") {
        let start = search + relative;
        let end = start + "bearer".len();
        let boundary_before = start == 0
            || !text[..start]
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let next_is_space = text[end..].chars().next().is_some_and(char::is_whitespace);
        if !boundary_before || !next_is_space {
            search = end;
            continue;
        }
        let ws_len = text[end..]
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(text[end..].len());
        let token_start = end + ws_len;
        if token_start >= text.len() {
            search = end;
            continue;
        }
        let token_len = text[token_start..]
            .find(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')' | ']' | '"' | '\''))
            .unwrap_or(text.len() - token_start);
        let token_end = token_start + token_len;
        let token = &text[token_start..token_end];
        if token == REDACTED || is_template_reference(token) {
            search = token_end;
            continue;
        }
        out.push_str(&text[cursor..token_start]);
        out.push_str(REDACTED);
        cursor = token_end;
        search = token_end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn redact_key_value_pairs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut token = String::new();
    for ch in text.chars() {
        if ch.is_whitespace() || matches!(ch, '&' | ';' | ',' | '?') {
            out.push_str(&redact_token(&token));
            token.clear();
            out.push(ch);
        } else {
            token.push(ch);
        }
    }
    out.push_str(&redact_token(&token));
    out
}

fn redact_token(token: &str) -> String {
    let Some(eq) = token.find('=') else {
        if token != REDACTED && looks_like_secret_value(token) {
            return REDACTED.to_string();
        }
        return token.to_string();
    };
    let key = &token[..eq];
    let value = &token[eq + 1..];
    if value.is_empty() {
        return token.to_string();
    }
    let key_trimmed = key.trim_matches(|c| c == '"' || c == '\'' || c == '(' || c == '[');
    if key_is_sensitive(key_trimmed) {
        if is_template_reference(value) {
            return token.to_string();
        }
        return format!("{key}={}", redact_template_keeping_refs(value));
    }
    if looks_like_secret_value(value) {
        if is_template_reference(value) {
            return token.to_string();
        }
        return format!("{key}={REDACTED}");
    }
    token.to_string()
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        text.chars().take(max).collect()
    }
}

#[cfg(test)]
#[path = "mcp_redact_test.rs"]
mod tests;
