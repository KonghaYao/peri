//! Rivet transport for the per-session command port.
//!
//! [`RivetDispatch`] routes every call to the session's Rivet actor. Routing
//! key: `ActorKey::new(logicalId).segments()` (`design §3.3`). It owns no
//! session state and makes no business decision: the row's `rootSessionId` is
//! decided inside the actor, so a create never reads the old row here.
//!
//! [`RivetSwarmService`] is the compatibility alias the bootstrap and the
//! gateway tests use: the shared [`ProductionSwarmService`] over this
//! dispatcher. Subscriptions are one forwarded task per SSE client: dropping
//! the client drops its broadcast receiver, the task stops, and the actor's
//! HTTP callback ends. Turns are unaffected.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::HeaderMap;
use reqwest::Method;
use rivetkit::client::{Client, GetOptions, GetOrCreateOptions};
use rivetkit::TypedActorHandle;
use tokio::sync::broadcast;

use crate::actor::swarm::{
    ActionEnvelope, Create, Delete, Get, GetSubagent, GetTurn, ListItems, ListSubagents, ListTurns,
    Overlay, RespondRequiredAction, Submit, Subscribe, SubscribeOutcome, SwarmActor, Update,
    ACTOR_NAME,
};
use crate::domain::{
    ActorKey, Cursor, EventCursor, InputOutcome, InputSubmission, ItemPage, ItemsWindow, LogicalId,
    OfficialSubagent, OfficialTurn, SessionView, StreamEvent, SubagentPage, SubagentsWindow,
    SwarmError, TurnPage, TurnsWindow,
};
use crate::event_stream::FrameParser;
use crate::sandbox::SandboxClient;
use crate::service::{
    ApprovalReceipt, CreateSessionCommand, CreateSessionResult, EventSubscription,
    ProductionSwarmService, SessionCommands, SessionOverlay, SessionUpdateCommand,
};
use crate::store::{store_failure, SwarmSessionRow, SwarmStore};

/// Adapter configuration. The channel capacity bounds how far a slow SSE client
/// may fall behind before it receives a `gap` event.
#[derive(Clone, Debug)]
pub struct RivetServiceConfig {
    pub channel_capacity: usize,
    /// Deployment-level sandbox service for `environments` and the live overlay
    /// on `sessions.retrieve`. 没有配置时，环境操作按现有桥失败契约返回。
    pub sandbox: Option<SandboxClient>,
}

impl Default for RivetServiceConfig {
    fn default() -> Self {
        Self {
            channel_capacity: 256,
            sandbox: None,
        }
    }
}

/// Transport-only dispatcher: typed action encoding, actor event streams and
/// the incremental `read_items` read. `store` is used only to resolve the SSE
/// tail and to reject an unknown session before opening a stream.
pub struct RivetDispatch {
    client: Client,
    store: Arc<dyn SwarmStore>,
    channel_capacity: usize,
}

impl std::fmt::Debug for RivetDispatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RivetDispatch")
            .field("channel_capacity", &self.channel_capacity)
            .finish_non_exhaustive()
    }
}

impl RivetDispatch {
    #[must_use]
    pub fn new(client: Client, store: Arc<dyn SwarmStore>, channel_capacity: usize) -> Self {
        Self {
            client,
            store,
            channel_capacity,
        }
    }

    fn handle(&self, logical_id: &LogicalId) -> Result<TypedActorHandle<SwarmActor>, SwarmError> {
        let handle = self
            .client
            .get_or_create(
                ACTOR_NAME,
                actor_key(logical_id),
                GetOrCreateOptions::default(),
            )
            .map_err(|error| {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    error = %error,
                    "swarm actor handle resolution failed"
                );
                SwarmError::upstream_unavailable("swarm_actor_handle")
            })?;
        Ok(TypedActorHandle::new(handle))
    }

    /// Resolve a handle for an existing key only.
    ///
    /// `get` maps to the engine's `GetForKey` query, which fails instead of
    /// creating. A list overlay probe must never mint an actor, so it is the
    /// only caller and an unresolvable key is simply "no live host".
    fn existing_handle(&self, logical_id: &LogicalId) -> Option<TypedActorHandle<SwarmActor>> {
        match self
            .client
            .get(ACTOR_NAME, actor_key(logical_id), GetOptions::default())
        {
            Ok(handle) => Some(TypedActorHandle::new(handle)),
            Err(error) => {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    error = %error,
                    "swarm actor handle lookup failed"
                );
                None
            }
        }
    }

    async fn call<M>(
        &self,
        handle: &TypedActorHandle<SwarmActor>,
        action: M,
    ) -> Result<M::Output, SwarmError>
    where
        SwarmActor: rivetkit::Handler<M>,
        M: rivetkit::Action,
    {
        handle.send(action).await.map_err(|error| {
            tracing::warn!(
                action = M::NAME,
                error = %error,
                "swarm actor action failed"
            );
            SwarmError::upstream_unavailable("swarm_actor")
        })
    }

    async fn require_row(&self, logical_id: &LogicalId) -> Result<SwarmSessionRow, SwarmError> {
        self.store
            .swarm_get_session(logical_id.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?
            .ok_or_else(|| SwarmError::unknown_agent(logical_id.as_str()))
    }

    /// Open the actor event stream and forward decoded events to a broadcast
    /// channel. The actor replays its own backlog, so the returned subscription
    /// has no local backlog.
    ///
    /// [`EventCursor::Tail`] sends **no** `afterSeq`: the actor then starts at
    /// its tail and forwards live events only.
    async fn open(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        let handle = self.handle(logical_id)?;
        let path = match start.cursor() {
            Some(cursor) => format!("/events?afterSeq={}", cursor.value()),
            None => "/events".to_owned(),
        };
        let response = handle
            .inner()
            .fetch(&path, Method::GET, HeaderMap::new(), None)
            .await
            .map_err(|error| {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    cursor = start.cursor().map_or(0, Cursor::value),
                    error = %error,
                    "swarm actor event stream failed"
                );
                SwarmError::upstream_unavailable("swarm_actor_stream")
            })?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            // The actor reports why it refused (budget, activation, row); keep
            // the reason so the public 503 can carry `subscription_budget_exhausted`.
            let reason = response
                .text()
                .await
                .ok()
                .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok())
                .and_then(|body| {
                    body.pointer("/error/details/reason")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "swarm_actor_stream".to_owned());
            tracing::warn!(
                logical_id = logical_id.as_str(),
                status,
                reason = %reason,
                "swarm actor refused the event stream"
            );
            return Err(SwarmError::subscription_unavailable(
                "swarm_actor_stream",
                &reason,
            ));
        }
        let (sender, receiver) = broadcast::channel(self.channel_capacity.max(1));
        // The actor replays from the cursor, so the subscription tail starts at
        // the stored MAX(seq) (or the client cursor if the store read fails)
        // and advances with every forwarded item.
        let tail = Arc::new(AtomicU64::new(
            match self.store.swarm_last_seq(logical_id.as_str()).await {
                Ok(seq) => seq,
                Err(error) => {
                    tracing::warn!(
                        logical_id = logical_id.as_str(),
                        error = %error,
                        "swarm last seq read failed; heartbeat starts from the cursor"
                    );
                    start.cursor().map_or(0, Cursor::value)
                }
            },
        ));
        tokio::spawn(forward_stream(response, sender, Arc::clone(&tail)));
        Ok(EventSubscription::new(Vec::new(), receiver, tail))
    }

    /// Incremental read used when a stream reports a gap: returns the next page
    /// of persisted items after `after`.
    pub async fn read_items(
        &self,
        logical_id: &LogicalId,
        after: u64,
        limit: u32,
    ) -> Result<SubscribeOutcome, SwarmError> {
        let handle = self.handle(logical_id)?;
        let envelope: ActionEnvelope<SubscribeOutcome> = self
            .call(
                &handle,
                Subscribe {
                    logical_id: logical_id.as_str().to_owned(),
                    after_seq: after,
                    limit,
                },
            )
            .await?;
        envelope.into_result()
    }
}

/// Routing key segments shared by `get` and `get_or_create` (`design §3.3`).
fn actor_key(logical_id: &LogicalId) -> Vec<String> {
    ActorKey::new(logical_id.clone())
        .segments()
        .iter()
        .map(|segment| (*segment).to_owned())
        .collect()
}

/// Parse the actor SSE stream and forward domain events. Ends when the client
/// side (all broadcast receivers) or the actor stream goes away.
async fn forward_stream(
    response: reqwest::Response,
    sender: broadcast::Sender<StreamEvent>,
    tail: Arc<AtomicU64>,
) {
    let mut parser = FrameParser::new();
    let mut chunks = response.bytes_stream();
    loop {
        let chunk = tokio::select! {
            biased;
            () = sender.closed() => return,
            chunk = chunks.next() => chunk,
        };
        let Some(chunk) = chunk else { return };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => {
                tracing::warn!(error = %error, "swarm actor stream read failed");
                return;
            }
        };
        for frame in parser.push(&chunk) {
            let Some(event) = frame.into_stream_event() else {
                continue;
            };
            if let Some(seq) = event.item_seq() {
                // Persisted by the actor before the frame was sent.
                tail.fetch_max(seq, Ordering::Relaxed);
            }
            if sender.send(event).is_err() {
                // No viewer left: dropping the response closes the actor
                // callback. The turn itself is not cancelled (`design §6.2`).
                return;
            }
        }
    }
}

#[async_trait]
impl SessionCommands for RivetDispatch {
    async fn create_session(
        &self,
        command: CreateSessionCommand,
    ) -> Result<CreateSessionResult, SwarmError> {
        let logical_id = command.logical_id.clone();
        let handle = self.handle(&logical_id)?;
        let action = Create {
            logical_id: logical_id.as_str().to_owned(),
            cwd: command.cwd.to_string_lossy().into_owned(),
            model: command.model,
            instructions: command.instructions,
            mcp_tools: command.mcp_tools,
            metadata: command.metadata,
            prompt_cache_options: command.prompt_cache_options,
            initial_input: command.initial_input,
            initial_input_id: command.initial_input_id,
            saved_agent: command.saved_agent,
            environment: command.environment,
            environment_id: command.environment_id,
            vault_ids: command.vault_ids,
            vault_allowed_domains: command.vault_allowed_domains,
            root_session_id: command.root_session_id,
            defer_initial_turn: command.defer_initial_turn,
        };
        let envelope: ActionEnvelope<CreateSessionResult> = self.call(&handle, action).await?;
        envelope.into_result()
    }

    async fn get_session(&self, logical_id: &LogicalId) -> Result<SessionView, SwarmError> {
        let handle = self.handle(logical_id)?;
        let envelope: ActionEnvelope<SessionView> = self
            .call(
                &handle,
                Get {
                    logical_id: logical_id.as_str().to_owned(),
                },
            )
            .await?;
        envelope.into_result()
    }

    async fn update_session(
        &self,
        logical_id: &LogicalId,
        command: SessionUpdateCommand,
    ) -> Result<SessionView, SwarmError> {
        let handle = self.handle(logical_id)?;
        let action = Update {
            logical_id: logical_id.as_str().to_owned(),
            model: command.model,
            mcp_tools: command.mcp_tools,
            metadata: command.metadata,
            prompt_cache_options: command.prompt_cache_options,
            vault_ids: command.vault_ids,
        };
        let envelope: ActionEnvelope<SessionView> = self.call(&handle, action).await?;
        envelope.into_result()
    }

    async fn delete_session(&self, logical_id: &LogicalId) -> Result<(), SwarmError> {
        let handle = self.handle(logical_id)?;
        let action = Delete {
            logical_id: logical_id.as_str().to_owned(),
        };
        let envelope: ActionEnvelope<crate::domain::SessionDeleted> =
            self.call(&handle, action).await?;
        envelope.into_result().map(|_| ())
    }

    async fn list_turns(
        &self,
        logical_id: &LogicalId,
        window: TurnsWindow,
    ) -> Result<TurnPage, SwarmError> {
        let handle = self.handle(logical_id)?;
        let action = ListTurns {
            logical_id: logical_id.as_str().to_owned(),
            order: window.order,
            after: window.after,
            limit: window.limit,
        };
        let envelope: ActionEnvelope<TurnPage> = self.call(&handle, action).await?;
        envelope.into_result()
    }

    async fn get_turn(
        &self,
        logical_id: &LogicalId,
        turn_id: &str,
    ) -> Result<OfficialTurn, SwarmError> {
        let handle = self.handle(logical_id)?;
        let action = GetTurn {
            logical_id: logical_id.as_str().to_owned(),
            turn_id: turn_id.to_owned(),
        };
        let envelope: ActionEnvelope<OfficialTurn> = self.call(&handle, action).await?;
        envelope.into_result()
    }

    async fn list_subagents(
        &self,
        logical_id: &LogicalId,
        window: SubagentsWindow,
    ) -> Result<SubagentPage, SwarmError> {
        let handle = self.handle(logical_id)?;
        let action = ListSubagents {
            logical_id: logical_id.as_str().to_owned(),
            order: window.order,
            after: window.after,
            limit: window.limit,
        };
        let envelope: ActionEnvelope<SubagentPage> = self.call(&handle, action).await?;
        envelope.into_result()
    }

    async fn get_subagent(
        &self,
        logical_id: &LogicalId,
        subagent_id: &str,
    ) -> Result<OfficialSubagent, SwarmError> {
        let handle = self.handle(logical_id)?;
        let action = GetSubagent {
            logical_id: logical_id.as_str().to_owned(),
            subagent_id: subagent_id.to_owned(),
        };
        let envelope: ActionEnvelope<OfficialSubagent> = self.call(&handle, action).await?;
        envelope.into_result()
    }

    async fn accept_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        let handle = self.handle(logical_id)?;
        let action = Submit {
            logical_id: logical_id.as_str().to_owned(),
            input_id: submission.input_id,
            kind: submission.kind,
            mode: submission.mode,
            text: submission.text,
            attachments: submission.attachments,
            plugin_selections: submission.plugin_selections,
            original_draft: submission.original_draft,
        };
        let envelope: ActionEnvelope<InputOutcome> = self.call(&handle, action).await?;
        // The actor owns the host and the managed turn: the gateway only sees
        // the receipt, never execution state (P3 D7).
        envelope.into_result()
    }

    /// Cluster semantics: the action returns once the actor committed the
    /// receipt and handed the turn off. Callers that need a terminal wait on
    /// the stream (`P3 D7`).
    async fn submit_input(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<InputOutcome, SwarmError> {
        self.accept_input(logical_id, submission).await
    }

    async fn list_items(
        &self,
        logical_id: &LogicalId,
        window: ItemsWindow,
    ) -> Result<ItemPage, SwarmError> {
        let handle = self.handle(logical_id)?;
        let action = ListItems {
            logical_id: logical_id.as_str().to_owned(),
            order: window.order,
            after: window.after,
            after_id: window.after_id,
            limit: window.limit,
        };
        let envelope: ActionEnvelope<ItemPage> = self.call(&handle, action).await?;
        envelope.into_result()
    }

    async fn subscribe(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<EventSubscription, SwarmError> {
        // Unknown sessions are 404 before any stream is opened; the row also
        // carries the `rootSessionId` the actor must be hosting.
        let row = self.require_row(logical_id).await?;
        tracing::debug!(
            logical_id = logical_id.as_str(),
            root_session_id = %row.root_session_id,
            after_seq = start.cursor().map_or(0, Cursor::value),
            replay = start.cursor().is_some(),
            "swarm gateway subscribing through the actor"
        );
        self.open(logical_id, start).await
    }

    async fn open_stream(&self, logical_id: &LogicalId) -> Result<EventSubscription, SwarmError> {
        // Tail: the create response must not replay history from before this
        // stream (`design §4.3`). A failure is a pre-subscribe failure: nothing
        // was created yet, so it must be a retryable 503, never a closed stream.
        self.open(logical_id, EventCursor::Tail)
            .await
            .map_err(|error| {
                if error.kind() == crate::domain::ErrorKind::BadGateway {
                    SwarmError::subscription_unavailable(
                        "swarm_actor_stream",
                        "upstream_unavailable",
                    )
                } else {
                    error
                }
            })
    }

    async fn live_overlay(
        &self,
        logical_id: &LogicalId,
    ) -> Result<Option<SessionOverlay>, SwarmError> {
        // A list probe never creates an actor: `get` resolves an existing key
        // only. An absent, asleep, or unreachable actor has no live facts, which
        // is the empty overlay, not a page failure.
        let Some(handle) = self.existing_handle(logical_id) else {
            return Ok(None);
        };
        let action = Overlay {
            logical_id: logical_id.as_str().to_owned(),
        };
        let envelope: ActionEnvelope<SessionOverlay> = match handle.send(action).await {
            Ok(envelope) => envelope,
            Err(error) => {
                tracing::warn!(
                    logical_id = logical_id.as_str(),
                    error = %error,
                    "swarm actor overlay probe failed; the session has no reachable host"
                );
                return Ok(None);
            }
        };
        // Domain failures (a routed id mismatch, a store failure inside the
        // actor) stay errors; only transport absence is `None`.
        envelope.into_result().map(Some)
    }

    async fn respond_required_action(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
        decision: crate::domain::ApprovalDecision,
        input_id: Option<String>,
    ) -> Result<ApprovalReceipt, SwarmError> {
        let handle = self.handle(logical_id)?;
        let envelope: ActionEnvelope<ApprovalReceipt> = self
            .call(
                &handle,
                RespondRequiredAction {
                    logical_id: logical_id.as_str().to_owned(),
                    request_id: request_id.to_owned(),
                    decision,
                    input_id,
                },
            )
            .await?;
        envelope.into_result()
    }
}

/// Compatibility entry point: the shared production service over Rivet.
pub type RivetSwarmService = ProductionSwarmService<Arc<RivetDispatch>>;

impl ProductionSwarmService<Arc<RivetDispatch>> {
    /// `client` must be built with the same pool as the registry that serves
    /// actors; `store` is the same deployment store the actors write.
    #[must_use]
    pub fn new(client: Client, store: Arc<dyn SwarmStore>, config: RivetServiceConfig) -> Self {
        let dispatch = Arc::new(RivetDispatch::new(
            client,
            Arc::clone(&store),
            config.channel_capacity,
        ));
        Self::with_commands(store, config.sandbox, dispatch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn environment_surface_delegates_instead_of_falling_back_to_the_trait_default() {
        use crate::domain::ErrorCode;
        use crate::service::SwarmService;
        use crate::store::MemorySwarmStore;
        use rivetkit::client::ClientConfig;

        // The trait default answers every environment call with a bare 503 that
        // names only the operation. The production adapter delegates to
        // `service::environments`, which names the missing sandbox service.
        let store: Arc<dyn SwarmStore> = Arc::new(MemorySwarmStore::new());
        let service = RivetSwarmService::new(
            Client::new(ClientConfig::new("http://127.0.0.1:1")),
            store,
            RivetServiceConfig::default(),
        );

        let error = service
            .create_environment()
            .await
            .expect_err("no sandbox service");
        assert_eq!(error.code(), ErrorCode::SandboxBridgeUnavailable);
        assert_eq!(error.details()["reason"], "unconfigured");
        assert_eq!(
            error.details()["variable"],
            "PERI_SWARM_SANDBOX_BASE_URL",
            "the delegation must reach the sandbox-precondition error, not the trait default"
        );
    }

    #[tokio::test]
    async fn idle_sse_stops_upstream_when_last_viewer_leaves() {
        let bytes = futures::stream::pending::<Result<Vec<u8>, std::io::Error>>();
        let body = reqwest::Body::wrap_stream(bytes);
        let response = reqwest::Response::from(axum::http::Response::new(body));
        let (events, viewer) = broadcast::channel(1);
        let last_viewer = events.subscribe();
        let task = forward_stream(response, events, Arc::new(AtomicU64::new(0)));
        tokio::pin!(task);
        assert!(futures::poll!(&mut task).is_pending());
        drop(viewer);
        assert!(futures::poll!(&mut task).is_pending());
        drop(last_viewer);
        assert!(futures::poll!(&mut task).is_ready());
    }
}
