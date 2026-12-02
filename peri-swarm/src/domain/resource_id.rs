//! Swarm-owned resource identity.
//!
//! IDs are minted by the service layer, never by a store (`.peri/plans/
//! swarm-agents-automations-templates.md` §2.4): a store that received an ID it
//! did not generate must not silently replace it. Vaults and the Agents
//! resources share the same UUIDv7 format, so one helper owns the spelling.

use uuid::Uuid;

/// Reusable agent (`/v1/agents/{agent_id}`).
pub const AGENT_ID_PREFIX: &str = "agent_";
/// Reusable environment template (`/v1/agents/environments/templates/{id}`).
pub const ENVIRONMENT_TEMPLATE_ID_PREFIX: &str = "tmpl_";
/// Saved automation (`/v1/agents/automations/{id}`).
pub const AUTOMATION_ID_PREFIX: &str = "auto_";
/// One automation delivery (`/v1/agents/automations/{id}/invocations/{id}`).
pub const AUTOMATION_INVOCATION_ID_PREFIX: &str = "inv_";

/// Mint one prefixed UUIDv7 identity.
///
/// UUIDv7 is time ordered, so the id keyset used by the list endpoints is also
/// close to creation order; the timestamps remain authoritative.
#[must_use]
pub fn issue_id(prefix: &str) -> String {
    format!("{prefix}{}", Uuid::now_v7())
}

#[cfg(test)]
#[path = "resource_id_test.rs"]
mod tests;
