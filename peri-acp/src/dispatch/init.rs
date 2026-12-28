//! The same ACP v2 handshake is required on every connection, including setup.

use peri_acp_types::mcp_apps_facade::McpAppsCapability;
use peri_acp_types::peri_caps::{PERI_EVENT_SCHEMA, PERI_EVENT_SCHEMA_KEY};
use peri_acp_types::PeriCaps;
use serde_json::{json, Value};

use crate::transport::types::AcpError;

const PROTOCOL_VERSION: u16 = 2;

/// The client declares its highest supported version. Peri can select only 2.
pub fn validate_initialize(params: &Value) -> Result<(), AcpError> {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .and_then(|version| u16::try_from(version).ok())
        .ok_or_else(|| AcpError::new(-32602, "ACP protocolVersion must be a uint16"))?;
    if requested < PROTOCOL_VERSION {
        return Err(AcpError::new(-32022, "Unsupported ACP protocolVersion")
            .with_data(json!({"requested": requested, "supported": [PROTOCOL_VERSION]})));
    }
    if params.get("clientCapabilities").is_some() || params.get("clientInfo").is_some() {
        return Err(AcpError::new(-32602, "Use ACP v2 info and capabilities"));
    }
    if !["name", "version"].iter().all(|field| {
        params["info"][*field]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    }) || params.get("capabilities").is_some_and(|c| !c.is_object())
        || params["capabilities"]
            .get("_meta")
            .is_some_and(|meta| !meta.is_object() && !meta.is_null())
    {
        return Err(AcpError::new(-32602, "Invalid ACP v2 info or capabilities"));
    }
    if let Some(meta) = params["capabilities"]["_meta"].as_object() {
        let caps = PeriCaps::from_client_meta(meta);
        if (meta.contains_key(PERI_EVENT_SCHEMA_KEY) || caps.consumes_peri_events())
            && caps.event_schema != Some(PERI_EVENT_SCHEMA)
        {
            return Err(
                AcpError::new(-32602, "Unsupported Peri event schema").with_data(json!({
                    "reason": "unsupported_peri_event_schema",
                    "supported": [PERI_EVENT_SCHEMA],
                })),
            );
        }
    }
    Ok(())
}

pub(crate) fn initialize_response(capabilities: Value) -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "info": {"name":"peri", "title":"Peri", "version":env!("CARGO_PKG_VERSION")},
        "capabilities": capabilities
    })
}

/// Derive capability metadata from the same negotiated values the host enforces.
pub fn build_initialize_response(peri_caps: &PeriCaps, apps: Option<&McpAppsCapability>) -> Value {
    let mut meta = peri_caps.to_agent_meta();
    if let Some(apps) = apps {
        meta.insert(
            "peri.mcpApps".into(),
            serde_json::to_value(apps).expect("serializable MCP Apps capability"),
        );
    }
    initialize_response(json!({
        "_meta":meta,
        "session":{
            "prompt":{"image":{}},
            "mcp":{"stdio":{},"http":{},"acp":{}},
            "delete":{}, "fork":{}
        }
    }))
}

#[cfg(test)]
#[path = "init_test.rs"]
mod tests;
