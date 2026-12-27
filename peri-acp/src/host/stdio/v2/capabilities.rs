//! Client capabilities that affect stdio routing.

use peri_acp_types::peri_caps::{PERI_EVENT_SCHEMA, PERI_EVENT_SCHEMA_KEY};
use peri_acp_types::PeriCaps;
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ClientCapabilities {
    pub elicitation_form: bool,
    pub elicitation_url: bool,
    pub extensions: bool,
    pub event_schema_two: bool,
    pub agent_event: bool,
    pub agent_activity: bool,
    pub user_input_queue: bool,
}

impl ClientCapabilities {
    pub(super) fn capture(params: &Value) -> Self {
        let capabilities = &params["capabilities"];
        let elicitation = &capabilities["elicitation"];
        let caps = capabilities["_meta"]
            .as_object()
            .map(PeriCaps::from_client_meta)
            .unwrap_or_default();
        Self {
            elicitation_form: elicitation["form"].is_object(),
            elicitation_url: elicitation["url"].is_object(),
            extensions: capabilities["_meta"]["peri.extensions"] == true,
            event_schema_two: caps.uses_event_schema_two(),
            agent_event: caps.agent_event,
            agent_activity: caps.agent_activity,
            user_input_queue: caps.user_input_queue,
        }
    }

    /// The in-process host advertises more operations than this transport can
    /// dispatch. Only publish the intersection with the negotiated wire surface.
    pub(super) fn negotiate(&mut self, response: &mut Value) {
        self.extensions &= response["capabilities"]["_meta"]["peri.extensions"] == true;
        self.event_schema_two &= response["capabilities"]["_meta"][PERI_EVENT_SCHEMA_KEY].as_u64()
            == Some(u64::from(PERI_EVENT_SCHEMA));
        self.agent_event &=
            self.event_schema_two && response["capabilities"]["_meta"]["peri.agentEvent"] == true;
        self.agent_activity &= self.event_schema_two
            && response["capabilities"]["_meta"]["peri.agentActivity"] == true;
        self.user_input_queue &= self.event_schema_two
            && response["capabilities"]["_meta"]["peri.userInputQueue"] == true;
        if let Some(meta) = response
            .pointer_mut("/capabilities/_meta")
            .and_then(Value::as_object_mut)
        {
            meta.retain(|name, _| match name.as_str() {
                PERI_EVENT_SCHEMA_KEY => self.event_schema_two,
                "peri.agentEvent" => self.agent_event,
                "peri.agentActivity" => self.agent_activity,
                "peri.userInputQueue" => self.user_input_queue,
                _ => self.extensions && (name == "peri.mcpApps" || supports_meta(name)),
            });
        }
        if !self.extensions {
            if !self.event_schema_two {
                if let Some(capabilities) = response["capabilities"].as_object_mut() {
                    capabilities.remove("_meta");
                }
            }
            if let Some(mcp) = response
                .pointer_mut("/capabilities/session/mcp")
                .and_then(Value::as_object_mut)
            {
                mcp.remove("acp");
            }
        }
        if let Some(session) = response
            .pointer_mut("/capabilities/session")
            .and_then(Value::as_object_mut)
        {
            session.remove("fork");
        }
    }

    pub(super) fn supports_peer(self, method: &str, params: &Value) -> bool {
        match method {
            "session/request_permission" => true,
            "elicitation/create" => match params.get("mode").and_then(Value::as_str) {
                Some("url") => self.elicitation_url,
                Some("form") => self.elicitation_form,
                _ => false,
            },
            "mcp/message" => self.extensions,
            _ => false,
        }
    }
}

/// Only negotiate the Peri capabilities backed by the stdio method and
/// notification tables. In particular, the in-process history window suppresses
/// ordinary replay and requires additional body and child browsing methods.
pub(super) fn is_event_meta(name: &str) -> bool {
    matches!(
        name,
        PERI_EVENT_SCHEMA_KEY | "peri.agentEvent" | "peri.agentActivity" | "peri.userInputQueue"
    )
}

pub(super) fn supports_meta(name: &str) -> bool {
    !name.starts_with("peri.")
        || is_event_meta(name)
        || matches!(
            name,
            "peri.extensions"
                | "peri.tokenStats"
                | "peri.usageCoverage"
                | "peri.skillNames"
                | "peri.replay"
                | "peri.unstableEvent"
                | "peri.planEntryActiveForm"
                | "peri.systemReminder"
                | "peri.userInputQueue.toolBoundary"
                | "peri.userInputQueue.pluginSelections"
                | "peri.sessionWorkspaceV1"
                | "peri.historyPagination"
        )
}

/// Only explicitly negotiated public extensions can reach the shared host.
/// Internal operations (including those used to settle prompts) stay private.
pub(super) fn extension_request(method: &str) -> bool {
    matches!(
        method,
        "session/input/snapshot"
            | "session/input/enqueue"
            | "session/input/dispatch"
            | "session/input/takeback"
            | "session/bg-tasks"
            | "session/cancel-bg-task"
            | "session/rename"
            | "_peri/history/read"
            | "peri/mcp/apps/list"
            | "peri/mcp/apps/attach"
            | "peri/mcp/apps/request"
            | "peri/mcp/apps/cancel"
            | "peri/mcp/apps/detach"
            | "peri/mcp/apps/close"
            | "peri/mcp/apps/rerun"
    )
}

#[cfg(test)]
#[path = "capabilities_test.rs"]
mod tests;
