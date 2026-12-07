//! Caller-declared MCP tool parsing (`design §2.2`).
//!
//! The parser keeps the accepted public declaration verbatim where the
//! deployment can execute it and refuses fields with no runtime here. The
//! capability matrix itself lives in [`crate::service::agents`], shared with the
//! saved-agent registry.

use std::collections::BTreeMap;

use peri_acp_types::mcp_tool_policy::ToolAllowlist;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::CreateSessionBody;
use crate::domain::{McpConnectionOrigin, McpHeader, McpToolSpec, SwarmError};
use crate::service::agents::{ensure_mcp_applicable, McpApplicability};

/// One raw tool entry. Every known field is read as a [`Value`] so the
/// normalizer can name the offending path; unknown fields are preserved in
/// [`McpToolBody::extra`] instead of being rejected.
#[derive(Debug, Deserialize)]
struct McpToolBody {
    #[serde(rename = "type", default)]
    kind: Option<Value>,
    #[serde(default)]
    server_label: Option<Value>,
    #[serde(default)]
    server_url: Option<Value>,
    #[serde(default)]
    headers: Option<Value>,
    /// Official `transport` object (`openai@7.60.0`, `agents.d.ts:3726`).
    /// Kept as a raw value so the normalizer names the offending nested path.
    #[serde(default)]
    transport: Option<Value>,
    #[serde(default)]
    require_approval: Option<Value>,
    /// Official `allowed_tools` declaration. Validated by
    /// [`validate_allowed_tools`] and stored verbatim (arrays and the supported
    /// object shapes); the host enforces it at bridge construction.
    #[serde(default)]
    allowed_tools: Option<Value>,
    /// Official fields that have no runtime in this deployment. They are
    /// parsed here only so the shared applicability rule can name them; none
    /// of them is stored in [`McpToolSpec`].
    #[serde(default)]
    credential_id: Option<Value>,
    #[serde(default)]
    required: Option<Value>,
    #[serde(default)]
    connection_origin: Option<Value>,
    #[serde(default)]
    request_metadata: Option<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// Normalize caller-declared tools into typed MCP declarations (`design §2.2`).
///
/// Accepts the OpenAI Agents API MCP tool shape at both the flat and the nested
/// `agent` position. The official `transport` object wins: `transport.type ==
/// "http"` maps its `server_url`/`headers` onto [`McpToolSpec`] and its
/// `authorization` becomes an `Authorization` header unless that header is
/// already present; a value without an auth scheme gets the `Bearer` prefix,
/// while `"Bearer ..."`/`"Basic ..."` is kept verbatim. The earlier flat
/// `server_url`/`headers` shape remains as a deprecated alias; when both shapes
/// carry a URL they must agree. `stdio` and unknown transport types are a
/// stated gap (`unsupported_tool`), never a misleading `server_url` report. Nothing is filtered by name, URL or
/// credential policy: only shapes that cannot be represented as an
/// [`McpToolSpec`] are rejected, and every rejection names its field path.
/// Non-MCP tool types are an implementation gap reported as `unsupported_tool`,
/// never silently dropped.
pub fn resolve_tools(body: &CreateSessionBody) -> Result<Vec<McpToolSpec>, SwarmError> {
    let flat = declared_tools(&body.tools, "tools")?;
    let nested = match body.agent.as_ref() {
        Some(agent) => declared_tools(&agent.tools, "agent.tools")?,
        None => &[],
    };
    let (declared, prefix) = match (flat.is_empty(), nested.is_empty()) {
        (true, true) => return Ok(Vec::new()),
        (false, true) => (flat, "tools"),
        (true, false) => (nested, "agent.tools"),
        (false, false) if flat == nested => (flat, "tools"),
        (false, false) => {
            return Err(
                SwarmError::invalid_input("flat and nested `agent` tools disagree")
                    .with_details(json!({ "field": "tools" })),
            );
        }
    };
    declared
        .iter()
        .enumerate()
        .map(|(index, value)| normalize_tool(prefix, index, value))
        .collect::<Result<Vec<_>, _>>()
        .and_then(|specs| ensure_unique_server_labels(specs, prefix))
}

fn declared_tools<'a>(
    value: &'a crate::domain::UpdateField<Value>,
    field: &'a str,
) -> Result<&'a [Value], SwarmError> {
    match value {
        crate::domain::UpdateField::Keep | crate::domain::UpdateField::Clear => Ok(&[]),
        crate::domain::UpdateField::Set(Value::Array(items)) => Ok(items),
        crate::domain::UpdateField::Set(_) => {
            Err(invalid_tool(field.to_owned(), "tools must be an array"))
        }
    }
}

fn normalize_tool(prefix: &str, index: usize, value: &Value) -> Result<McpToolSpec, SwarmError> {
    let path = format!("{prefix}[{index}]");
    let body: McpToolBody = serde_json::from_value(value.clone()).map_err(|_| {
        invalid_tool(
            path.clone(),
            "tool entry must be an object in the OpenAI Agents API tool shape",
        )
    })?;
    let kind = match body.kind.as_ref() {
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => {
            return Err(invalid_tool(
                format!("{path}.type"),
                "tool type must be a string",
            ));
        }
        None => {
            return Err(invalid_tool(
                format!("{path}.type"),
                "tool entry must declare `type`",
            ));
        }
    };
    if kind != "mcp" {
        return Err(SwarmError::unsupported_tool(kind, &format!("{path}.type")));
    }

    let transport = match body.transport.as_ref() {
        None | Some(Value::Null) => None,
        Some(value) => Some(official_transport(&path, value)?),
    };
    let server_url = match &transport {
        None => required_tool_string(body.server_url.as_ref(), &format!("{path}.server_url"))?,
        Some(transport) => {
            let legacy =
                optional_tool_string(body.server_url.as_ref(), &format!("{path}.server_url"))?;
            if let Some(legacy) = legacy {
                if legacy != transport.server_url {
                    return Err(invalid_tool(
                        format!("{path}.transport"),
                        "top-level `server_url` and `transport.server_url` disagree",
                    ));
                }
            }
            transport.server_url.clone()
        }
    };
    // The official `transport.headers` object wins when both shapes supply
    // headers; the flat `headers` field is the deprecated alias.
    let mut headers = match transport
        .as_ref()
        .and_then(|transport| transport.headers.as_ref())
    {
        Some(headers) => normalize_headers(Some(headers), &format!("{path}.transport.headers"))?,
        None => normalize_headers(body.headers.as_ref(), &format!("{path}.headers"))?,
    };
    let mut spec = McpToolSpec::new(
        required_tool_string(body.server_label.as_ref(), &format!("{path}.server_label"))?,
        server_url,
    );
    if let Some(authorization) = transport.and_then(|transport| transport.authorization) {
        let has_authorization = headers
            .iter()
            .any(|header| header.name.eq_ignore_ascii_case("authorization"));
        if !has_authorization {
            headers.push(McpHeader {
                name: "Authorization".to_owned(),
                value: authorization_header_value(&authorization),
            });
            headers.sort_by(|left, right| left.name.cmp(&right.name));
        }
    }
    spec.headers = headers;
    spec.require_approval = verbatim_tool_value(
        body.require_approval.as_ref(),
        &format!("{path}.require_approval"),
        &[ValueKind::String, ValueKind::Object],
    )?;
    spec.allowed_tools = validate_allowed_tools(
        body.allowed_tools.as_ref(),
        &format!("{path}.allowed_tools"),
    )?;
    ensure_tool_applicable(&body, &path)?;
    // `defer_loading` 是**Peri 扩展**：官方 `AgentToolResourceMcp` 没有这个字段
    // （它只存在于 `function` 工具上），所以这里必须显式校验而不是当作未知字段忽略。
    // 语义是 server 级：false → 该 server 全部工具 direct；省略 / true → deferred。
    // `null` 一律拒绝，不做“当作省略”的宽容。值本身仍按原样保留在 `extra` 里，
    // canonical JSON 形状不变。
    if let Some(value) = body.extra.get("defer_loading") {
        if !value.is_boolean() {
            return Err(invalid_tool(
                format!("{path}.defer_loading"),
                "defer_loading must be a boolean",
            ));
        }
    }
    spec.extra = body.extra;
    Ok(spec)
}

fn invalid_tool(field: impl Into<String>, reason: &str) -> SwarmError {
    SwarmError::invalid_input(reason).with_details(json!({ "field": field.into() }))
}

/// Type-check the official MCP capability fields, then run the single shared
/// rejection matrix. `allowed_tools` is validated separately by
/// [`validate_allowed_tools`] (its shape rules and the `read_only` rejection
/// live in `peri_acp_types::mcp_tool_policy`, the single parsing authority).
fn ensure_tool_applicable(body: &McpToolBody, path: &str) -> Result<(), SwarmError> {
    let credential_id = match body.credential_id.as_ref() {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(invalid_tool(
                format!("{path}.credential_id"),
                "credential_id must be a string or null",
            ))
        }
    };
    let required = match body.required.as_ref() {
        None => false,
        Some(Value::Bool(required)) => *required,
        Some(_) => {
            return Err(invalid_tool(
                format!("{path}.required"),
                "required must be a boolean",
            ))
        }
    };
    let connection_origin = match body.connection_origin.as_ref() {
        None => McpConnectionOrigin::Service,
        Some(Value::String(origin)) if origin == "service" => McpConnectionOrigin::Service,
        Some(Value::String(origin)) if origin == "environment" => McpConnectionOrigin::Environment,
        Some(_) => {
            return Err(invalid_tool(
                format!("{path}.connection_origin"),
                "connection_origin must be `service` or `environment`",
            ))
        }
    };
    let request_metadata = match body.request_metadata.as_ref() {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        Some(_) => {
            return Err(invalid_tool(
                format!("{path}.request_metadata"),
                "request_metadata must be an object",
            ))
        }
    };
    ensure_mcp_applicable(
        McpApplicability {
            credential_id: credential_id.as_deref(),
            connection_origin,
            request_metadata: &request_metadata,
            required,
        },
        path,
    )
}

/// One official `McpTransportParam` entry (`agents.d.ts:3726`) after
/// validation. Only `type: "http"` maps onto an [`McpToolSpec`]; this
/// deployment has no process runtime for `stdio`.
struct OfficialTransport {
    server_url: String,
    headers: Option<Value>,
    authorization: Option<String>,
}

fn official_transport(path: &str, value: &Value) -> Result<OfficialTransport, SwarmError> {
    let Some(object) = value.as_object() else {
        return Err(invalid_tool(
            format!("{path}.transport"),
            "transport must be an object in the OpenAI Agents API shape",
        ));
    };
    let transport_path = format!("{path}.transport");
    let kind = match object.get("type") {
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => {
            return Err(invalid_tool(
                format!("{transport_path}.type"),
                "transport type must be a string",
            ));
        }
        None => {
            return Err(invalid_tool(
                format!("{transport_path}.type"),
                "transport must declare `type`",
            ));
        }
    };
    // `stdio` is part of the official union but cannot be executed here; an
    // unknown transport type is equally explicit instead of a misleading
    // `server_url` report.
    if kind != "http" {
        return Err(SwarmError::unsupported_mcp_transport(
            kind,
            &format!("{transport_path}.type"),
        ));
    }
    let server_url_path = format!("{transport_path}.server_url");
    let server_url = match optional_tool_string(object.get("server_url"), &server_url_path)? {
        Some(url) => url,
        None => {
            return Err(invalid_tool(
                server_url_path,
                "field is required by the MCP transport shape",
            ));
        }
    };
    Ok(OfficialTransport {
        server_url,
        headers: match object.get("headers") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.clone()),
        },
        authorization: optional_tool_string(
            object.get("authorization"),
            &format!("{transport_path}.authorization"),
        )?,
    })
}

fn required_tool_string(value: Option<&Value>, field: &str) -> Result<String, SwarmError> {
    optional_tool_string(value, field)?
        .ok_or_else(|| invalid_tool(field, "field is required by the MCP tool shape"))
}

fn optional_tool_string(value: Option<&Value>, field: &str) -> Result<Option<String>, SwarmError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(text) = value.as_str() else {
        return Err(invalid_tool(field, "field must be a string"));
    };
    if text.trim().is_empty() {
        return Err(invalid_tool(field, "field must not be empty"));
    }
    Ok(Some(text.to_owned()))
}

/// Build the `Authorization` header value from official
/// `transport.authorization`.
///
/// Official clients send both the bare token (Responses API: "provide the
/// token here") and a complete credential (`"Bearer token"`, `"Basic ..."`;
/// Agents API: "the authorization value sent to the MCP server"), so the
/// `Bearer` prefix is only added when no auth scheme is present.
fn authorization_header_value(authorization: &str) -> String {
    if has_auth_scheme_prefix(authorization) {
        authorization.to_owned()
    } else {
        format!("Bearer {authorization}")
    }
}

/// Whether `value` starts with an HTTP auth scheme token (RFC 7235) followed
/// by whitespace, e.g. `Bearer ` or `Basic `. Equivalent to the anchored
/// pattern `^[A-Za-z][A-Za-z0-9!#$%&'*+.^_`|~-]*\s+`.
fn has_auth_scheme_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let is_scheme_char = byte.is_ascii_alphabetic()
            || (index > 0
                && (byte.is_ascii_digit()
                    || matches!(
                        byte,
                        b'!' | b'#'
                            | b'$'
                            | b'%'
                            | b'&'
                            | b'\''
                            | b'*'
                            | b'+'
                            | b'.'
                            | b'^'
                            | b'_'
                            | b'`'
                            | b'|'
                            | b'~'
                            | b'-'
                    )));
        if !is_scheme_char {
            break;
        }
        index += 1;
    }
    index > 0
        && bytes
            .get(index)
            .is_some_and(|byte| byte.is_ascii_whitespace())
}

fn normalize_headers(value: Option<&Value>, field: &str) -> Result<Vec<McpHeader>, SwarmError> {
    let mut headers = match value {
        None | Some(Value::Null) => Vec::new(),
        // Object form: `{"name": "value"}`. `serde_json`'s map is sorted by
        // name, so this form is canonical without further sorting.
        Some(Value::Object(map)) => map
            .iter()
            .map(|(name, value)| {
                let Some(text) = value.as_str() else {
                    return Err(invalid_tool(
                        format!("{field}.{name}"),
                        "header value must be a string",
                    ));
                };
                Ok(McpHeader {
                    name: name.clone(),
                    value: text.to_owned(),
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        // Array form: `[{"name": ..., "value": ...}]`, repeated names allowed.
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let path = format!("{field}[{index}]");
                let Some(object) = item.as_object() else {
                    return Err(invalid_tool(
                        path,
                        "header must be an object with `name` and `value`",
                    ));
                };
                Ok(McpHeader {
                    name: required_tool_string(object.get("name"), &format!("{path}.name"))?,
                    value: required_tool_string(object.get("value"), &format!("{path}.value"))?,
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(invalid_tool(
                field,
                "headers must be an object or an array of {name,value}",
            ));
        }
    };
    // Stable sort so both accepted shapes produce one canonical order while
    // repeated names keep their relative order.
    headers.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(headers)
}

#[derive(Clone, Copy)]
enum ValueKind {
    String,
    Object,
}

fn verbatim_tool_value(
    value: Option<&Value>,
    field: &str,
    allowed: &[ValueKind],
) -> Result<Option<Value>, SwarmError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let matches = allowed.iter().any(|kind| match kind {
        ValueKind::String => value.is_string(),
        ValueKind::Object => value.is_object(),
    });
    if !matches {
        return Err(invalid_tool(
            field,
            "field has a shape this contract cannot record verbatim",
        ));
    }
    Ok(Some(value.clone()))
}

/// Validate one `allowed_tools` declaration and keep it **verbatim**.
///
/// The shape rules (and the `read_only` rejection) live in
/// [`ToolAllowlist::parse`], the single parsing authority shared with the ACP
/// host and the bridge runtime. Only the storage value stays verbatim here: it
/// is what `compare_attach` compares and what the session row echoes back.
///
/// - `null` / absent ⇒ `None` (no narrowing);
/// - supported shapes ⇒ `Some(original)` (an empty array denies every tool);
/// - shape errors ⇒ `400 invalid_input` with `details.field` naming the layer;
/// - `{"read_only": true}` ⇒ `422 unsupported_contract`: rmcp documents that
///   tool annotations must never drive client tool-use decisions, so a
///   server-authoritative read-only hint cannot be an authorization boundary.
fn validate_allowed_tools(value: Option<&Value>, field: &str) -> Result<Option<Value>, SwarmError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    match ToolAllowlist::parse(value) {
        Ok(_) => Ok(Some(value.clone())),
        Err(error) => {
            let path = allowed_tools_error_path(field, &error.path);
            if error.reason
                == peri_acp_types::mcp_tool_policy::TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE
            {
                Err(SwarmError::unsupported_contract_field(
                    &path,
                    peri_acp_types::mcp_tool_policy::TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE,
                ))
            } else {
                Err(invalid_tool(path, error.reason))
            }
        }
    }
}

fn allowed_tools_error_path(field: &str, suffix: &str) -> String {
    if suffix.is_empty() {
        field.to_owned()
    } else if suffix.starts_with('[') {
        format!("{field}{suffix}")
    } else {
        format!("{field}.{suffix}")
    }
}

/// Reject duplicate `server_label`s before anything reaches ACP.
///
/// The label is the policy identity: two entries with the same label would make
/// `allowed_tools` ambiguous (which declaration applies to which connection?).
/// ACP rejects the duplicate too, but maps to `-32602` without a field path;
/// this pre-check keeps the precise `details.field` for the caller.
fn ensure_unique_server_labels(
    specs: Vec<McpToolSpec>,
    prefix: &str,
) -> Result<Vec<McpToolSpec>, SwarmError> {
    let mut seen = BTreeMap::new();
    for (index, spec) in specs.iter().enumerate() {
        if seen.insert(spec.server_label.as_str(), index).is_some() {
            return Err(invalid_tool(
                format!("{prefix}[{index}].server_label"),
                "duplicate_server_label",
            ));
        }
    }
    Ok(specs)
}

pub fn resolve_tools_value(value: &Value, field: &str) -> Result<Vec<McpToolSpec>, SwarmError> {
    let declared = match value {
        Value::Null => &[][..],
        Value::Array(items) => items.as_slice(),
        _ => return Err(invalid_tool(field.to_owned(), "tools must be an array")),
    };
    declared
        .iter()
        .enumerate()
        .map(|(index, value)| normalize_tool(field, index, value))
        .collect::<Result<Vec<_>, _>>()
        .and_then(|specs| ensure_unique_server_labels(specs, field))
}
