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
//! HTTP callback ends. Turns are unaffected. A stream the actor closed without
//! a terminal `gap` (read error, truncated response, engine drop) ends with
//! `gap(transport)` instead of silently truncating.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::HeaderMap;
use reqwest::Method;
use rivetkit::client::{Client, GetOptions, GetOrCreateOptions};
use rivetkit::TypedActorHandle;
use tokio::sync::broadcast;

use super::actor::{
    ActionEnvelope, ActionFailure, Create, Delete, Get, GetSubagent, GetTurn, ListItems,
    ListSubagents, ListTurns, Overlay, RespondRequiredAction, Submit, Subscribe, SubscribeOutcome,
    SwarmActor, Update, ACTOR_NAME,
};
use super::actor_key;
use crate::dispatch::wire::FrameParser;
use crate::domain::{
    Cursor, EventCursor, GapReason, InputOutcome, InputSubmission, ItemPage, ItemsWindow,
    LogicalId, OfficialSubagent, OfficialTurn, SessionView, StreamEvent, SubagentPage,
    SubagentsWindow, SwarmError, TurnPage, TurnsWindow,
};
use crate::sandbox::SandboxClient;
use crate::service::{
    ApprovalReceipt, CreateSessionCommand, CreateSessionResult, EventSubscription,
    ProductionSwarmService, SessionCommands, SessionOverlay, SessionUpdateCommand,
    SubscriptionStream,
};
use crate::store::SwarmStore;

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

/// The dispatcher never reads a row directly. Existence and replay are
/// checked by the executor that owns the subscription.
pub struct RivetDispatch {
    client: Client,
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

fn registration_tail(headers: &HeaderMap, cursor: u64) -> Result<u64, SwarmError> {
    let mut values = headers.get_all(super::TAIL_HEADER).iter();
    // A previous actor version only reports progress through item frames.
    let Some(value) = values.next() else {
        return Ok(cursor);
    };
    value
        .to_str()
        .ok()
        .filter(|value| values.next().is_none() && value.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| SwarmError::subscription_unavailable("swarm_actor_stream", "invalid_tail"))
}

impl RivetDispatch {
    #[must_use]
    pub fn new(client: Client, _store: Arc<dyn SwarmStore>, channel_capacity: usize) -> Self {
        Self::from_client(client, channel_capacity)
    }

    /// Dispatch owns only the transport. Reads of durable state live in the
    /// service or the addressed executor.
    #[must_use]
    pub fn from_client(client: Client, channel_capacity: usize) -> Self {
        Self {
            client,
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

    /// Open the actor event stream and forward decoded events to a broadcast
    /// channel. The actor replays its own backlog, so the returned subscription
    /// has no local backlog.
    ///
    /// [`EventCursor::Tail`] sends **no** `afterSeq`: the actor then starts at
    /// its tail and forwards live events only.
    async fn open(
        &self,
        logical_id: &LogicalId,
        start: Option<EventCursor>,
    ) -> Result<EventSubscription, SwarmError> {
        let handle = self.handle(logical_id)?;
        let path = match start {
            Some(cursor) => match cursor.cursor() {
                Some(after) => format!("/events?afterSeq={}", after.value()),
                None => "/events?existing=1".to_owned(),
            },
            None => "/events".to_owned(),
        };
        let start = start.unwrap_or(EventCursor::Tail);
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
            // Decode only an actor's typed failure, never an arbitrary engine
            // error page. Keep the same status and machine code as local calls.
            let failure = read_failure(response).await;
            if let Some(error) = failure {
                return Err(error.into_swarm());
            }
            tracing::warn!(
                logical_id = logical_id.as_str(),
                status,
                "actor refused event stream"
            );
            return Err(SwarmError::subscription_unavailable(
                "swarm_actor_stream",
                "swarm_actor_stream",
            ));
        }
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|header| header.to_str().ok())
            .is_some_and(|mime| {
                mime.split(';')
                    .next()
                    .is_some_and(|m| m.trim().eq_ignore_ascii_case("text/event-stream"))
            })
        {
            return Err(SwarmError::subscription_unavailable(
                "swarm_actor_stream",
                "invalid_content_type",
            ));
        }
        let (sender, receiver) = broadcast::channel(self.channel_capacity.max(1));
        // Registration may precede replay. The heartbeat reports durable
        // progress while resume and gaps only follow delivered items.
        let start_seq = start.cursor().map_or(0, Cursor::value);
        let tail = Arc::new(AtomicU64::new(registration_tail(
            response.headers(),
            start_seq,
        )?));
        let (end, end_receiver) = tokio::sync::watch::channel(None);
        tokio::spawn(forward_stream(
            response.bytes_stream(),
            sender,
            Arc::clone(&tail),
            end,
        ));
        Ok(EventSubscription::starting_at(
            Vec::new(),
            SubscriptionStream::ending(receiver, end_receiver),
            tail,
            start_seq,
        ))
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

async fn read_failure(mut response: reqwest::Response) -> Option<ActionFailure> {
    #[derive(serde::Deserialize)]
    struct Failure {
        error: ActionFailure,
    }
    let read = async {
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len().saturating_add(chunk.len()) > 64 * 1024 {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Failure>(&body)
            .ok()
            .map(|v| v.error)
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), read)
        .await
        .ok()
        .flatten()
}

/// Parse the actor SSE stream and forward domain events. Ends when the client
/// side (all broadcast receivers) or the actor stream goes away.
///
/// A read error or an EOF that was not preceded by a terminal `gap` sets the
/// subscription's end reason to `transport`: the viewer then receives one
/// `gap(transport)` and EOF instead of a silently truncated stream. Ranges are
/// filled in per reader by [`crate::stream::ActiveSubscription`], which knows
/// the last `item.seq` that reader actually rendered.
async fn forward_stream<S, E>(
    chunks: S,
    sender: broadcast::Sender<StreamEvent>,
    tail: Arc<AtomicU64>,
    end: tokio::sync::watch::Sender<Option<GapReason>>,
) where
    S: futures::Stream<Item = Result<bytes::Bytes, E>>,
    E: std::fmt::Display,
{
    futures::pin_mut!(chunks);
    let mut parser = FrameParser::new();
    loop {
        let chunk = tokio::select! {
            biased;
            () = sender.closed() => return,
            chunk = chunks.next() => chunk,
        };
        let Some(chunk) = chunk else { break };
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(error) => {
                tracing::warn!(error = %error, "swarm actor stream read failed");
                let _ = end.send(Some(GapReason::Transport));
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
            let terminal = matches!(event, StreamEvent::Gap { .. });
            if sender.send(event).is_err() {
                // No viewer left: dropping the response closes the actor
                // callback. The turn itself is not cancelled (`design §6.2`).
                return;
            }
            if terminal {
                // A gap is the last frame of its stream: do not append a
                // second, transport-level one.
                return;
            }
        }
        if parser.failed() {
            tracing::warn!("actor SSE frame exceeded its budget or contained invalid UTF-8");
            break;
        }
    }
    // The actor stream ended without a gap (its own generation ended, the
    // engine dropped the callback, or the response was truncated): the reader
    // still needs an explicit terminal frame.
    let _ = end.send(Some(GapReason::Transport));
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

    async fn read_history(
        &self,
        id: &LogicalId,
        query: crate::domain::HistoryQuery,
    ) -> Result<crate::domain::HistoryPage, SwarmError> {
        let action = super::actor::ReadHistory {
            logical_id: id.as_str().to_owned(),
            query,
        };
        let response: ActionEnvelope<crate::domain::HistoryPage> =
            self.call(&self.handle(id)?, action).await?;
        response.into_result()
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
        self.open(logical_id, Some(start)).await
    }

    async fn open_stream(&self, logical_id: &LogicalId) -> Result<EventSubscription, SwarmError> {
        // Tail: the create response must not replay history from before this
        // stream (`design §4.3`). A failure is a pre-subscribe failure: nothing
        // was created yet, so it must be a retryable 503, never a closed stream.
        self.open(logical_id, None).await.map_err(|error| {
            if error.kind() == crate::domain::ErrorKind::BadGateway {
                SwarmError::subscription_unavailable("swarm_actor_stream", "upstream_unavailable")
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
        let dispatch = Arc::new(RivetDispatch::from_client(client, config.channel_capacity));
        Self::with_commands(store, config.sandbox, dispatch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actor_tail_is_progress_and_never_the_resume_cursor() {
        let mut headers = HeaderMap::new();
        let cursor = 3;
        assert_eq!(registration_tail(&headers, cursor).unwrap(), cursor);
        headers.insert(super::super::TAIL_HEADER, "9".parse().unwrap());
        assert_eq!(registration_tail(&headers, 0).unwrap(), 9);
        assert_eq!(registration_tail(&headers, cursor).unwrap(), 9);
        headers.append(super::super::TAIL_HEADER, "7".parse().unwrap());
        assert!(registration_tail(&headers, cursor).is_err());
        for bad in ["-1", "+2", "18446744073709551616", "NaN", ""] {
            headers.insert(super::super::TAIL_HEADER, bad.parse().unwrap());
            assert!(registration_tail(&headers, cursor).is_err());
        }
    }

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
        let (end, _end_receiver) = tokio::sync::watch::channel(None);
        let last_viewer = events.subscribe();
        let task = forward_stream(
            response.bytes_stream(),
            events,
            Arc::new(AtomicU64::new(0)),
            end,
        );
        tokio::pin!(task);
        assert!(futures::poll!(&mut task).is_pending());
        drop(viewer);
        assert!(futures::poll!(&mut task).is_pending());
        drop(last_viewer);
        assert!(futures::poll!(&mut task).is_ready());
    }

    fn item_frame(seq: u64) -> String {
        let item = crate::domain::ItemView {
            id: format!("itim_{seq}"),
            seq,
            item_id: format!("itim_{seq}"),
            kind: crate::domain::ItemKind::Message,
            source: crate::domain::ItemSource::root(),
            payload: serde_json::json!({ "text": format!("item-{seq}") }),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            truncated: false,
        };
        format!(
            "event: item\nid: {seq}\ndata: {}\n\n",
            serde_json::to_string(&item).expect("item json")
        )
    }

    /// An upstream EOF that was not preceded by a terminal `gap` still ends the
    /// subscription explicitly: the viewer gets `gap(transport)`, never a
    /// silently truncated stream. The tail follows forwarded items only.
    #[tokio::test]
    async fn an_upstream_eof_reports_a_transport_end_and_keeps_unknown_frames() {
        let body = format!(
            "{}event: agent.session.future\ndata: {{\"type\":\"agent.session.future\"}}\n\n",
            item_frame(9)
        );
        let chunks = futures::stream::iter(vec![Ok::<_, std::io::Error>(bytes::Bytes::from(body))]);
        let (events, mut viewer) = broadcast::channel(16);
        let (end, end_reason) = tokio::sync::watch::channel(None);
        let tail = Arc::new(AtomicU64::new(4));
        forward_stream(chunks, events, Arc::clone(&tail), end).await;

        let mut seen = Vec::new();
        while let Ok(event) = viewer.try_recv() {
            seen.push(event);
        }
        assert!(matches!(seen[0], StreamEvent::Item(ref item) if item.seq == 9));
        assert_eq!(
            seen[1],
            StreamEvent::Raw(crate::domain::RawFrame {
                event: "agent.session.future".to_owned(),
                id: None,
                data: "{\"type\":\"agent.session.future\"}".to_owned(),
            }),
            "an unknown inner frame reaches the public layer unchanged"
        );
        assert_eq!(
            tail.load(Ordering::Relaxed),
            9,
            "the tail advances with forwarded items only"
        );
        assert_eq!(
            *end_reason.borrow(),
            Some(GapReason::Transport),
            "an upstream EOF without a gap is a transport end"
        );
    }

    /// An actor gap is already the terminal frame: the gateway must not append
    /// a second, transport-level one.
    #[tokio::test]
    async fn an_upstream_gap_is_not_followed_by_a_transport_gap() {
        let body = "event: gap\ndata: {\"fromSeq\":8,\"toSeq\":9,\"reason\":\"host_gone\"}\n\n";
        let chunks = futures::stream::iter(vec![Ok::<_, std::io::Error>(bytes::Bytes::from(body))]);
        let (events, mut viewer) = broadcast::channel(16);
        let (end, end_reason) = tokio::sync::watch::channel(None);
        forward_stream(chunks, events, Arc::new(AtomicU64::new(0)), end).await;

        assert_eq!(
            viewer.try_recv().expect("the actor gap is forwarded"),
            StreamEvent::Gap {
                from_seq: 8,
                to_seq: 9,
                reason: GapReason::HostGone,
            }
        );
        assert!(viewer.try_recv().is_err(), "no second gap");
        assert_eq!(
            *end_reason.borrow(),
            None,
            "the gap already ended the stream"
        );
    }

    /// A read failure is reported the same way as an EOF.
    #[tokio::test]
    async fn an_upstream_read_error_reports_a_transport_end() {
        let chunks = futures::stream::iter(vec![Err::<bytes::Bytes, std::io::Error>(
            std::io::Error::other("connection reset"),
        )]);
        let (events, viewer) = broadcast::channel(16);
        let (end, end_reason) = tokio::sync::watch::channel(None);
        forward_stream(chunks, events, Arc::new(AtomicU64::new(0)), end).await;
        drop(viewer);
        assert_eq!(*end_reason.borrow(), Some(GapReason::Transport));
    }
}
