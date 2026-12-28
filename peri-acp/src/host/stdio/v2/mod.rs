//! ACP v2 stdio routing, foreground state and durable prompt acknowledgements.
//!
//! The shared host executes turns. Each session on this connection owns its
//! replay boundary, pending prompts and blocking peer requests.

mod capabilities;
mod config;
pub(in crate::host) mod errors;
mod lifecycle;
pub(in crate::host) mod list;
mod params;
mod prompts;
mod replay;
mod state;
mod updates;

#[cfg(test)]
#[path = "test_harness.rs"]
mod harness;

use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::permission::{PermissionMode, SharedPermissionMode};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::transport::types::{AcpError, IncomingMessage, RequestId};
use crate::transport::AcpTransport;

use capabilities::ClientCapabilities;

use state::{Attach, Connection, Foreground, Reply, Routed};

pub(in crate::host) const INPUT: &str = "_peri/stdio-v2/input";
pub(in crate::host) const WITHDRAW: &str = "_peri/stdio-v2/withdraw";
pub(in crate::host) const CANCEL: &str = "_peri/stdio-v2/cancel";
pub(in crate::host) const CLOSE: &str = "_peri/stdio-v2/close";
pub(in crate::host) const SESSION_LIST: &str = "_peri/stdio-v2/session-list";

/// Methods v2 never advertises per-object cancellation for.
const OBJECT_CANCELS: [&str; 2] = ["terminal/cancel", "tool_call/cancel"];

/// The internal input reply state for a submission already in the transcript.
const HANDED_OFF: &str = "delivered";

/// Whether the host reported the prompt's message as already inserted.
fn handed_off(reply: &Value) -> bool {
    reply.get("state").and_then(Value::as_str) == Some(HANDED_OFF)
}

pub(super) struct V2Stdio {
    inner: Arc<dyn AcpTransport>,
    permissions: Arc<SharedPermissionMode>,
    wire: Mutex<Connection>,
}

impl V2Stdio {
    pub(super) fn new(
        inner: Arc<dyn AcpTransport>,
        permissions: Arc<SharedPermissionMode>,
    ) -> Self {
        Self {
            inner,
            permissions,
            wire: Mutex::default(),
        }
    }

    async fn update(&self, sid: &str, update: Value) -> Result<(), AcpError> {
        self.inner
            .send_notification("session/update", json!({"sessionId":sid,"update":update}))
            .await
    }

    /// Hold complete notification envelopes during replay. The envelope's
    /// metadata identifies the originating agent and replay generation.
    async fn emit(&self, slot: &mut state::Slot, params: Value) -> Result<(), AcpError> {
        if let Some(params) = replay::route_live(slot, params) {
            self.write(slot, params).await?;
        }
        Ok(())
    }

    async fn write(&self, slot: &mut state::Slot, params: Value) -> Result<(), AcpError> {
        let update = &params["update"];
        if update["sessionUpdate"] == "config_option_update" {
            if let Some(options) = update["configOptions"].as_array() {
                slot.config = options.clone();
            }
        }
        self.inner.send_notification("session/update", params).await
    }

    /// Publish one foreground snapshot, honouring the replay hold.
    async fn publish_state(
        &self,
        slot: &mut state::Slot,
        sid: &str,
        foreground: Foreground,
        stop_reason: Option<&str>,
    ) -> Result<(), AcpError> {
        self.emit(
            slot,
            updates::state_notification(sid, foreground, stop_reason, None),
        )
        .await
    }

    async fn inbound(&self, msg: IncomingMessage) -> Option<IncomingMessage> {
        let mut wire = self.wire.lock().await;
        match msg {
            IncomingMessage::Request { id, method, params } if method == "initialize" => {
                if wire.started
                    || wire
                        .replies
                        .values()
                        .any(|reply| matches!(reply, Reply::Initialize(_)))
                {
                    let _ = self
                        .inner
                        .send_response(id, Err(errors::already_initialized()))
                        .await;
                    return None;
                }
                let capabilities = ClientCapabilities::capture(&params);
                match params::initialize_params(params) {
                    Ok(params) => {
                        wire.replies
                            .insert(id.clone(), Reply::Initialize(capabilities));
                        Some(IncomingMessage::Request { id, method, params })
                    }
                    Err(error) => {
                        let _ = self.inner.send_response(id, Err(error)).await;
                        None
                    }
                }
            }
            IncomingMessage::Request { id, method, params } => {
                if wire.client.is_none() {
                    let _ = self
                        .inner
                        .send_response(id, Err(errors::not_initialized()))
                        .await;
                    return None;
                }
                wire.started = true;
                self.v2_request(&mut wire, id, method, params).await
            }
            IncomingMessage::Notification { method, params } => {
                wire.client?;
                self.notification(&mut wire, method, params).await
            }
            other @ IncomingMessage::Response { .. } => Some(other),
        }
    }

    /// The v2 method table. Unknown methods are rejected, never forwarded.
    async fn v2_request(
        &self,
        wire: &mut Connection,
        id: RequestId,
        method: String,
        params: Value,
    ) -> Option<IncomingMessage> {
        let routed = match method.as_str() {
            "session/new" | "session/resume"
                if !wire.extensions()
                    && params["mcpServers"].as_array().is_some_and(|servers| {
                        servers.iter().any(|server| server["type"] == "acp")
                    }) =>
            {
                Routed::Answered(Err(errors::invalid_params(
                    "MCP over ACP was not negotiated",
                )))
            }
            "session/new" => lifecycle::new_session(wire, id.clone(), &params),
            "session/resume" => lifecycle::resume_session(wire, id.clone(), &params),
            "session/list" => list::request(wire, id.clone(), &params),
            "session/close" => lifecycle::close_session(wire, id.clone(), &params),
            "session/delete" => lifecycle::delete_session(wire, id.clone(), &params),
            "session/prompt" => lifecycle::prompt(wire, id.clone(), &params),
            "session/set_config_option" => config::set_config_option(wire, id.clone(), &params),
            m if wire.extensions() && capabilities::extension_request(m) => {
                // The shared host authorizes storage reads and MCP Apps by
                // their own scoped identities. Queue and session operations
                // must address a completed attach on this connection.
                if m.starts_with("session/") {
                    let sid = params["sessionId"].as_str().unwrap_or_default();
                    if wire.slot(sid).is_none() {
                        let _ = self
                            .inner
                            .send_response(id, Err(errors::session_not_found(sid)))
                            .await;
                        return None;
                    }
                }
                Routed::Forward {
                    id: id.clone(),
                    method,
                    params,
                }
            }
            m if OBJECT_CANCELS.contains(&m) => {
                Routed::Answered(Err(errors::unsupported_object_cancel(m)))
            }
            _ => Routed::Answered(Err(errors::unknown_method(&method))),
        };
        self.settle(routed, id, wire.extensions()).await
    }

    async fn settle(
        &self,
        routed: Routed,
        answer_id: RequestId,
        extensions: bool,
    ) -> Option<IncomingMessage> {
        match routed {
            Routed::Forward {
                id,
                method,
                params: mut forwarded,
            } => {
                if !extensions {
                    updates::remove_meta(&mut forwarded);
                }
                Some(IncomingMessage::Request {
                    id,
                    method,
                    params: forwarded,
                })
            }
            Routed::Answered(result) => {
                let _ = self.inner.send_response(answer_id, result).await;
                None
            }
            Routed::Parked => None,
        }
    }

    /// Notifications the connection consumes instead of forwarding.
    async fn notification(
        &self,
        wire: &mut Connection,
        method: String,
        params: Value,
    ) -> Option<IncomingMessage> {
        match method.as_str() {
            // A cancel for a request id we can still withdraw settles that
            // prompt; anything else is ignored per the pinned rule (the original
            // request still has its own eventual reply).
            "$/cancel_request" => {
                let target = params
                    .get("requestId")
                    .cloned()
                    .and_then(|id| serde_json::from_value::<RequestId>(id).ok())
                    .and_then(|id| wire.prompt_target(&id))?;
                let (session_id, input_id) = target;
                let internal_id = RequestId::String(uuid::Uuid::now_v7().to_string());
                wire.replies
                    .insert(internal_id.clone(), Reply::Withdraw(input_id.clone()));
                Some(IncomingMessage::Request {
                    id: internal_id,
                    method: WITHDRAW.into(),
                    params: json!({"sessionId": session_id, "inputId": input_id}),
                })
            }
            "session/cancel" => {
                let sid = params.get("sessionId").and_then(Value::as_str)?.to_owned();
                // Validate the attempt in the host mailbox before revoking
                // anything. It may have been superseded by a newer turn.
                if let crate::host::notify::CancelTarget::Attempt { .. } =
                    crate::host::notify::cancel_target(&params)?
                {
                    if !wire.extensions() || !wire.slots.get(&sid)?.attached {
                        return None;
                    }
                    return Some(IncomingMessage::Notification { method, params });
                }
                let input_ids = {
                    let slot = wire
                        .slots
                        .get_mut(&sid)
                        // A cancel is still valid while the session replays or
                        // while a turn is already running through a pending
                        // cursorless resume: the turn is live even though the
                        // slot is re-attaching. Only an idle session with
                        // nothing to replay drops it (nothing is running).
                        .filter(|slot| {
                            slot.attach == Attach::Attached
                                || slot.is_replaying()
                                || !slot.foreground.is_idle()
                        })?;
                    // The cancelled turn's outstanding peer requests must not
                    // republish a foreground state afterwards.
                    slot.cancel_turn();
                    slot.prompts.pending_ids(&sid)
                };
                let internal_id = RequestId::String(uuid::Uuid::now_v7().to_string());
                wire.replies.insert(internal_id.clone(), Reply::Cancel);
                Some(IncomingMessage::Request {
                    id: internal_id,
                    method: CANCEL.into(),
                    params: json!({"sessionId": sid, "inputIds": input_ids}),
                })
            }
            "mcp/message" if wire.extensions() => {
                Some(IncomingMessage::Notification { method, params })
            }
            _ => None,
        }
    }

    /// Publish `running` for a turn that just started (or resumed) and settle a
    /// delivered prompt.
    async fn input_delivered(&self, wire: &mut Connection, sid: &str, input_id: &str) {
        let Some(slot) = wire.slots.get_mut(sid) else {
            return;
        };
        // A slot that is still attaching only accepts live events for a turn
        // that is already running (or while it replays), which is the one case
        // where the host streams activity before the setup reply. Dropping a
        // done event for such a turn would leave the foreground state running.
        if slot.attach != Attach::Attached && !slot.is_replaying() && slot.foreground.is_idle() {
            return;
        }

        let delivered = slot.prompts.accepted(sid, input_id);
        if slot.begin_turn() {
            let _ = self
                .publish_state(slot, sid, Foreground::Running, None)
                .await;
        }
        if let Some((message, waiters)) = delivered {
            let _ = self
                .emit(slot, json!({"sessionId":sid, "update":message}))
                .await;
            for waiter in waiters {
                let _ = self
                    .inner
                    .send_response(waiter, Ok(json!({"messageId": input_id})))
                    .await;
            }
        }
    }
}

#[async_trait]
impl AcpTransport for V2Stdio {
    fn owns_stdio_requests(&self) -> bool {
        true
    }

    fn allows_concurrent_sessions(&self) -> bool {
        // v2 sessions are addressed by id, so one connection may hold several.
        true
    }

    async fn observe_execution_failure(&self, sid: &str) {
        let mut wire = self.wire.lock().await;
        if wire.client.is_none() {
            return;
        }
        if let Some(slot) = wire.slots.get_mut(sid) {
            slot.execution_failed = true;
        }
    }

    async fn settle_withdrawn(&self, session_id: &str, input_ids: &[String]) {
        if input_ids.is_empty() {
            return;
        }
        let waiters = {
            let mut wire = self.wire.lock().await;
            if wire.client.is_none() {
                return;
            }
            let Some(slot) = wire.slots.get_mut(session_id) else {
                return;
            };
            input_ids
                .iter()
                .flat_map(|input| slot.prompts.reject_in_session(session_id, input))
                .collect::<Vec<_>>()
        };
        for waiter in waiters {
            let _ = self
                .inner
                .send_response(waiter, Err(errors::cancelled()))
                .await;
        }
    }

    async fn send_request(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        self.send_cancellable_request(method, params, CancellationToken::new())
            .await
    }

    async fn send_cancellable_request(
        &self,
        method: &str,
        params: Value,
        token: CancellationToken,
    ) -> Result<Value, AcpError> {
        let client = self
            .wire
            .lock()
            .await
            .client
            .ok_or_else(errors::not_initialized)?;
        if !client.supports_peer(method, &params) {
            return Err(errors::unknown_method(method));
        }
        let sid = params
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // Capture the foreground generation together with the `requires_action`
        // snapshot. A completion that outlived its turn must not overwrite the
        // state of a newer turn (which may already be `requires_action`).
        let mut blocked = None;
        if matches!(method, "session/request_permission" | "elicitation/create") {
            if let Some(sid) = sid.as_deref() {
                let mut wire = self.wire.lock().await;
                let step = wire.slots.get_mut(sid).and_then(|slot| {
                    slot.block()
                        .map(|(epoch, publish)| (slot.incarnation, epoch, publish))
                });
                if let Some((incarnation, epoch, publish)) = step {
                    if publish {
                        if let Some(slot) = wire.slots.get_mut(sid) {
                            self.publish_state(slot, sid, Foreground::RequiresAction, None)
                                .await?;
                        }
                    }
                    blocked = Some((incarnation, epoch));
                }
            }
        }
        let result = if blocked.is_some() {
            // The broker can drop its future when the turn stops. An owned
            // cancellable write still has to send the exact peer request ID.
            let inner = Arc::clone(&self.inner);
            let method = method.to_owned();
            let request_token = token.child_token();
            let _cancel_on_drop = request_token.clone().drop_guard();
            tokio::spawn(async move {
                inner
                    .send_cancellable_request(&method, params, request_token)
                    .await
            })
            .await
            .map_err(|_| AcpError::new(errors::INTERNAL, "Peer request task failed"))?
        } else {
            self.inner
                .send_cancellable_request(method, params, token.clone())
                .await
        };
        if let (Some((incarnation, epoch)), Some(sid)) = (blocked, sid.as_deref()) {
            let mut wire = self.wire.lock().await;
            let published = wire
                .slots
                .get_mut(sid)
                .is_some_and(|slot| slot.unblock(incarnation, epoch));
            if published {
                if let Some(slot) = wire.slots.get_mut(sid) {
                    self.publish_state(slot, sid, Foreground::Running, None)
                        .await?;
                }
            }
        }
        result
    }

    async fn send_notification(&self, method: &str, mut params: Value) -> Result<(), AcpError> {
        let mut wire = self.wire.lock().await;
        let Some(client) = wire.client else {
            return Err(errors::not_initialized());
        };
        let extensions = wire.extensions();
        let event_schema_two = client.event_schema_two;
        if method == "$/cancel_request" || (extensions && method == "mcp/message") {
            return self.inner.send_notification(method, params).await;
        }
        let Some(sid) = params
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return Ok(());
        };
        match method {
            "session/update" => {
                let Some(slot) = wire.slots.get_mut(&sid) else {
                    return Ok(());
                };
                let update = &params["update"];
                if update["sessionUpdate"] == "state_update" {
                    if slot.attach != Attach::Attached
                        && !slot.is_replaying()
                        && slot.foreground.is_idle()
                    {
                        return Ok(());
                    }
                    match update["state"].as_str() {
                        Some("running") => {
                            if !slot.begin_turn() {
                                return Ok(());
                            }
                        }
                        Some("idle") => {
                            // Only a committed withdrawal settles a separate queued prompt.
                            let failed = std::mem::take(&mut slot.execution_failed);
                            if !slot.end_turn() {
                                return Ok(());
                            }
                            if failed && update["stopReason"] != "cancelled" {
                                params["update"] = crate::session::event_sink::idle_update("error");
                            }
                        }
                        _ => return Ok(()),
                    }
                    if !extensions && !event_schema_two {
                        if let Some(object) = params.as_object_mut() {
                            object.remove("_meta");
                        }
                    } else if !event_schema_two {
                        if let Some(meta) = params["_meta"].as_object_mut() {
                            meta.remove("peri.runKind");
                            meta.remove(crate::session::event_sink::PENDING_CONTINUATION_KEY);
                        }
                    }
                    return self.emit(slot, params).await;
                }
                let replayed = replay::marked(&params, update);
                let reset = replayed && replay::reset_replayed_chunk(slot, update);
                let hold = slot.attach == Attach::Attaching
                    && !slot.is_replaying()
                    && updates::is_attach_held(update);
                for params in updates::project(params, reset, extensions) {
                    if replayed {
                        self.write(slot, params).await?;
                    } else if hold {
                        slot.hold(params);
                    } else {
                        self.emit(slot, params).await?;
                    }
                }
                return Ok(());
            }
            "peri/agent_event" => {
                // Only delivery affects prompt admission. Do not decode or copy
                // every other event (including full transcript snapshots).
                let event = &params["event"];
                if event["type"] == "user_input_delivered" {
                    if let Some(input_id) = event["value"]["input_id"].as_str() {
                        self.input_delivered(&mut wire, &sid, input_id).await;
                    }
                }
            }
            _ => {}
        }
        let subscribed = match method {
            "peri/agent_event" => match params["event"]["type"].as_str() {
                Some("user_input_delivered" | "user_input_queue_changed") => {
                    client.user_input_queue
                }
                _ => client.agent_event,
            },
            "peri/agent_activity" => client.agent_activity,
            "peri/unstable_event" => extensions,
            _ => false,
        };
        if subscribed && wire.slots.contains_key(&sid) {
            return self.inner.send_notification(method, params).await;
        }
        Ok(())
    }

    async fn recv(&self) -> Option<IncomingMessage> {
        loop {
            let message = self.inner.recv().await?;
            if let Some(message) = self.inbound(message).await {
                return Some(message);
            }
        }
    }

    async fn send_response(
        &self,
        id: RequestId,
        result: Result<Value, AcpError>,
    ) -> Result<(), AcpError> {
        let mut wire = self.wire.lock().await;
        let extensions = wire.extensions();
        let result = match wire.replies.remove(&id) {
            Some(Reply::Initialize(mut client)) => result.and_then(|mut response| {
                if response["protocolVersion"] != 2 {
                    return Err(errors::internal("Host did not negotiate ACP v2"));
                }
                client.negotiate(&mut response);
                wire.client = Some(client);
                self.permissions.store(PermissionMode::Default);
                Ok(response)
            }),
            Some(Reply::Input(input)) => {
                match result {
                    Err(error) => {
                        // A prompt's workspace/resource failure reaches the
                        // waiting client through this path; map it like every
                        // other v2 outbound host failure.
                        let error = errors::host_failure(error, errors::HostContext::Prompt);
                        for waiter in wire.reject_prompt(&input) {
                            self.inner.send_response(waiter, Err(error.clone())).await?;
                        }
                    }
                    // A keyed retry whose message is already in the transcript:
                    // no delivery event will follow it, so the original id is
                    // acknowledged here instead of waiting for one.
                    Ok(reply) if handed_off(&reply) => {
                        for waiter in wire.acknowledge_prompt(&input) {
                            let _ = self
                                .inner
                                .send_response(waiter, Ok(json!({"messageId": input})))
                                .await;
                        }
                    }
                    Ok(_) => {}
                }
                return Ok(());
            }
            Some(Reply::Cancel) => {
                if let Some(inputs) = result.as_ref().ok().and_then(Value::as_array) {
                    for input in inputs.iter().filter_map(Value::as_str) {
                        for waiter in wire.reject_prompt(input) {
                            self.inner
                                .send_response(waiter, Err(errors::cancelled()))
                                .await?;
                        }
                    }
                }
                return Ok(());
            }
            Some(Reply::Withdraw(input)) => {
                if result.is_ok() {
                    for waiter in wire.reject_prompt(&input) {
                        self.inner
                            .send_response(waiter, Err(errors::cancelled()))
                            .await?;
                    }
                }
                return Ok(());
            }
            Some(Reply::ConfigOptions(session)) => result.map(|mut value| {
                if let Some(options) = value["configOptions"].as_array() {
                    if let Some(slot) = wire.slots.get_mut(&session) {
                        slot.config = options.clone();
                    }
                }
                if !extensions {
                    updates::remove_meta(&mut value);
                }
                value
            }),
            Some(Reply::SessionList { client }) => {
                let result = result
                    .map_err(|error| errors::host_failure(error, errors::HostContext::SessionList));
                return self.inner.send_response(client, result).await;
            }
            Some(Reply::Setup {
                session,
                replay,
                owner,
            }) => {
                return replay::settle_setup(self, &mut wire, id, result, session, replay, owner)
                    .await;
            }
            Some(Reply::Close(sid) | Reply::Delete(sid)) if result.is_ok() => {
                Ok(self.teardown(&mut wire, &sid).await)
            }
            Some(Reply::Close(_) | Reply::Delete(_)) => {
                result.map_err(|error| errors::host_failure(error, errors::HostContext::Close))
            }
            None => result,
        };
        let result = result.map_err(errors::normalize);
        self.inner.send_response(id, result).await
    }
}

impl V2Stdio {
    /// Settle one session's pending prompts and drop its slot.
    ///
    /// A foreground turn is reported as `idle cancelled` first: close/delete end
    /// that work from the client's point of view, and the settlement replies
    /// (`-32800`) must not arrive before the state that explains them.
    async fn teardown(&self, wire: &mut Connection, sid: &str) -> Value {
        let event_schema_two = wire.client.is_some_and(|client| client.event_schema_two);
        let Some(slot) = wire.slots.get_mut(sid) else {
            return json!({});
        };
        let foreground = !slot.foreground.is_idle();
        let waiters = slot.prompts.reject_session(sid);
        slot.cancel_turn();
        if foreground {
            let _ = self
                .inner
                .send_notification(
                    "session/update",
                    updates::state_notification(
                        sid,
                        Foreground::Idle,
                        Some("cancelled"),
                        event_schema_two.then_some(false),
                    ),
                )
                .await;
        }
        for waiter in waiters {
            let _ = self
                .inner
                .send_response(waiter, Err(errors::cancelled()))
                .await;
        }
        wire.slots.remove(sid);
        json!({})
    }
}

#[cfg(test)]
#[path = "mod_test.rs"]
mod tests;

#[cfg(test)]
#[path = "errors_test.rs"]
mod errors_tests;

#[cfg(test)]
#[path = "cancel_test.rs"]
mod cancel_tests;

#[cfg(test)]
#[path = "boundary_test.rs"]
mod boundary_tests;
