//! Official `SessionAgentResource` projection and its persisted half.
//!
//! A session freezes the effective agent configuration at creation time. The
//! durable row keeps the identity in `agent_id` and the resolved attributes in
//! `agent_json`; `model`, `instructions` and the canonical MCP declaration stay
//! in their existing columns. [`SessionAgentResource`] is the single public
//! projection used by JSON responses and SSE frames alike.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::agents::{
    AgentReasoning, AgentText, Compaction, Experimental, McpConnectionOrigin, MultiAgent,
    ServiceTier,
};
use super::mcp::McpToolSpec;

/// Identity of the root session, which has no saved-agent reference.
pub const SESSION_AGENT_ROOT_ID: &str = "root";

/// Persisted `swarm_sessions.agent_json`: the resolved configuration attributes
/// that are not already stored in their own columns.
///
/// Every key is required. The v4 CHECK constraint enforces the same key set, so
/// a missing key is a corrupt row rather than a default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionAgentAttributes {
    pub name: Option<String>,
    pub reasoning: AgentReasoning,
    pub text: AgentText,
    pub service_tier: ServiceTier,
    pub multi_agent: MultiAgent,
    pub compaction: Compaction,
    pub experimental: Experimental,
}

/// Official `AgentToolResource` discriminator.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAgentToolKind {
    #[default]
    Mcp,
}

/// Public HTTP transport of an MCP tool. Only the URL is exposed; headers,
/// authorization and other runtime declarations never leave the store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionAgentToolTransport {
    Http { server_url: String },
}

/// One public `AgentToolResource` of a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionAgentToolResource {
    #[serde(rename = "type")]
    pub kind: SessionAgentToolKind,
    pub server_label: String,
    pub credential_id: Option<String>,
    pub transport: SessionAgentToolTransport,
    pub request_metadata: BTreeMap<String, Value>,
    pub allowed_tools: Option<Vec<String>>,
    pub required: bool,
    pub connection_origin: McpConnectionOrigin,
}

impl SessionAgentToolResource {
    /// Project one caller declaration without echoing credentials or headers.
    ///
    /// `allowed_tools` is echoed only in its historical string-array form. The
    /// filter-object form has no official equivalent and projects `null`; the
    /// deployment never enforced either shape.
    #[must_use]
    pub fn from_declaration(tool: &McpToolSpec) -> Self {
        Self {
            kind: SessionAgentToolKind::Mcp,
            server_label: tool.server_label.clone(),
            credential_id: None,
            transport: SessionAgentToolTransport::Http {
                server_url: public_server_url(&tool.server_url),
            },
            request_metadata: BTreeMap::new(),
            allowed_tools: historical_allowed_tools(tool.allowed_tools.as_ref()),
            required: false,
            connection_origin: McpConnectionOrigin::Service,
        }
    }
}

/// Remove userinfo, query and fragment before publishing a server URL.
///
/// A declaration that is not a parseable absolute HTTP(S) URL projects as an
/// empty string; execution keeps using the original declaration.
#[must_use]
pub fn public_server_url(raw: &str) -> String {
    let Ok(mut url) = url::Url::parse(raw) else {
        return String::new();
    };
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return String::new();
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

fn historical_allowed_tools(value: Option<&Value>) -> Option<Vec<String>> {
    let Value::Array(items) = value? else {
        return None;
    };
    items
        .iter()
        .map(|item| item.as_str().map(str::to_owned))
        .collect()
}

/// Official `SessionAgentResource` carried by `AgentSession.agent`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionAgentResource {
    pub id: String,
    pub name: Option<String>,
    /// Wire `model` is a string (`minLength: 0`); a row without one projects
    /// the empty string instead of inventing a deployment default.
    pub model: String,
    pub reasoning: AgentReasoning,
    pub text: AgentText,
    pub service_tier: ServiceTier,
    pub instructions: Option<String>,
    pub tools: Vec<SessionAgentToolResource>,
    pub multi_agent: MultiAgent,
    pub compaction: Compaction,
    pub experimental: Experimental,
}

impl SessionAgentResource {
    /// Project a persisted snapshot. `model` is the nullable row column.
    #[must_use]
    pub fn from_snapshot(
        agent_id: &str,
        attributes: &SessionAgentAttributes,
        model: Option<String>,
        mcp_tools: &[McpToolSpec],
        instructions: Option<String>,
    ) -> Self {
        Self {
            id: agent_id.to_owned(),
            name: attributes.name.clone(),
            model: model.unwrap_or_default(),
            reasoning: attributes.reasoning,
            text: attributes.text.clone(),
            service_tier: attributes.service_tier,
            instructions,
            tools: mcp_tools
                .iter()
                .map(SessionAgentToolResource::from_declaration)
                .collect(),
            multi_agent: attributes.multi_agent,
            compaction: attributes.compaction,
            experimental: attributes.experimental,
        }
    }

    /// Root projection for a row without a saved-agent reference.
    #[must_use]
    pub fn root(model: Option<String>, instructions: Option<String>) -> Self {
        Self::from_snapshot(
            SESSION_AGENT_ROOT_ID,
            &SessionAgentAttributes::default(),
            model,
            &[],
            instructions,
        )
    }
}

#[cfg(test)]
#[path = "session_agent_test.rs"]
mod tests;
