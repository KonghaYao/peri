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
    AgentReasoning, AgentText, Compaction, Experimental, ExperimentalPatch, McpConnectionOrigin,
    MultiAgent, ServiceTier,
};
use super::mcp::McpToolSpec;
use super::patch::UpdateField;

/// Identity of the root session, which has no saved-agent reference.
pub const SESSION_AGENT_ROOT_ID: &str = "root";

/// Persisted `swarm_sessions.agent_json`: the resolved configuration attributes
/// that are not already stored in their own columns.
///
/// Every key is required. The v4 CHECK constraint enforces the same key set, so
/// a missing key is a corrupt row rather than a default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionAgentAttributes {
    /// Required like every other key: a missing `name` is a corrupt row, while
    /// an explicit `null` is the root session's normal value.
    #[serde(deserialize_with = "deserialize_required_name")]
    pub name: Option<String>,
    pub reasoning: AgentReasoning,
    pub text: AgentText,
    pub service_tier: ServiceTier,
    pub multi_agent: MultiAgent,
    pub compaction: Compaction,
    pub experimental: Experimental,
}

/// Distinguish a missing `name` (rejected by the derive) from an explicit
/// `null` (decoded as `None`).
fn deserialize_required_name<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
}

/// Official `AgentToolResource` discriminator.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum SessionAgentToolKind {
    #[default]
    Mcp,
}

/// Public HTTP transport of an MCP tool. Only the URL is exposed; headers,
/// authorization and other runtime declarations never leave the store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum SessionAgentToolTransport {
    Http { server_url: String },
}

/// One public `AgentToolResource` of a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionAgentToolResource {
    #[serde(rename = "type")]
    pub kind: SessionAgentToolKind,
    pub server_label: String,
    #[schema(required = true)]
    pub credential_id: Option<String>,
    pub transport: SessionAgentToolTransport,
    pub request_metadata: BTreeMap<String, Value>,
    #[schema(required = true)]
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SessionAgentResource {
    pub id: String,
    #[schema(required = true)]
    pub name: Option<String>,
    /// Wire `model` is a string (`minLength: 0`); a row without one projects
    /// the empty string instead of inventing a deployment default.
    pub model: String,
    pub reasoning: AgentReasoning,
    pub text: AgentText,
    pub service_tier: ServiceTier,
    #[schema(required = true)]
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

/// Internal origin of a [`SavedAgentSelection`].
///
/// It selects the diagnostic path prefix of the applicability matrix: an
/// interactive session names the field `agent...`; an automation names
/// `target.agent...`. It is never accepted from a caller.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSelectionSource {
    #[default]
    Http,
    Automation,
}

impl AgentSelectionSource {
    /// Fixed prefix of every rejection produced while applying this selection.
    #[must_use]
    pub fn path_prefix(self) -> &'static str {
        match self {
            Self::Http => "agent",
            Self::Automation => "target.agent",
        }
    }
}

/// Session-local overrides of a saved agent (`SessionAgentConfigParam`).
///
/// Every field keeps the official tri-state: omitted inherits the saved
/// definition, `null` resets to the deployment default (or clears a nullable
/// field) and a value replaces the whole object/array. `experimental` merges by
/// key instead of replacing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAgentOverrides {
    #[serde(default, skip_serializing_if = "UpdateField::is_keep")]
    pub model: UpdateField<String>,
    #[serde(default, skip_serializing_if = "UpdateField::is_keep")]
    pub instructions: UpdateField<String>,
    #[serde(default, skip_serializing_if = "UpdateField::is_keep")]
    pub tools: UpdateField<Vec<McpToolSpec>>,
    #[serde(default, skip_serializing_if = "UpdateField::is_keep")]
    pub reasoning: UpdateField<AgentReasoning>,
    #[serde(default, skip_serializing_if = "UpdateField::is_keep")]
    pub text: UpdateField<AgentText>,
    #[serde(default, skip_serializing_if = "UpdateField::is_keep")]
    pub service_tier: UpdateField<ServiceTier>,
    #[serde(default, skip_serializing_if = "UpdateField::is_keep")]
    pub multi_agent: UpdateField<MultiAgent>,
    #[serde(default, skip_serializing_if = "UpdateField::is_keep")]
    pub compaction: UpdateField<Compaction>,
    /// `experimental: {}` keeps the saved value; a provided key overrides it.
    #[serde(default, skip_serializing_if = "experimental_patch_is_empty")]
    pub experimental: ExperimentalPatch,
}

fn experimental_patch_is_empty(patch: &ExperimentalPatch) -> bool {
    patch.time_awareness.is_none()
}

/// Typed selector crossing the gateway → Rivet actor boundary.
///
/// `overrides` is empty for an automation delivery; `source` only changes the
/// diagnostic path prefix and is never a caller-supplied field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedAgentSelection {
    pub id: String,
    #[serde(default)]
    pub overrides: SessionAgentOverrides,
    #[serde(default)]
    pub source: AgentSelectionSource,
}

impl SavedAgentSelection {
    /// Interactive create (`POST /v1/agents/sessions`) with inline overrides.
    #[must_use]
    pub fn http(id: impl Into<String>, overrides: SessionAgentOverrides) -> Self {
        Self {
            id: id.into(),
            overrides,
            source: AgentSelectionSource::Http,
        }
    }

    /// Automation delivery: no overrides, automation diagnostic paths.
    #[must_use]
    pub fn automation(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            overrides: SessionAgentOverrides::default(),
            source: AgentSelectionSource::Automation,
        }
    }

    /// Diagnostics prefix of this selection (never `root`).
    #[must_use]
    pub fn path_prefix(&self) -> &'static str {
        self.source.path_prefix()
    }
}

#[cfg(test)]
#[path = "session_agent_test.rs"]
mod tests;
