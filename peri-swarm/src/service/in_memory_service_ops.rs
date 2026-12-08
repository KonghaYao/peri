//! Inherent session/turn operations of the in-memory service.
//!
//! Child module of `in_memory.rs`: it shares the parent's private state and
//! helpers. The `impl SwarmService` trait surface stays in the parent file.

use super::*;

impl StreamHub {
    /// 注册接收端并检查每会话预算。
    ///
    /// 预算按接收端计数：drop receiver 即归还名额，没有需要手动释放的 lease。
    /// 接收端同时带上代次结束信号与终止原因。
    pub(super) fn register(&self, limit: usize) -> Result<SubscriptionStream, SwarmError> {
        let live = self.sender.subscribe();
        if self.sender.receiver_count() > limit.max(1) {
            return Err(SwarmError::subscription_budget_exhausted());
        }
        Ok(SubscriptionStream::ending(live, self.end.subscribe()))
    }
}

impl InMemorySwarmService {
    /// 覆盖每会话订阅预算；测试用它把上限压到可观察的小值。
    #[must_use]
    pub fn with_max_subscriptions(mut self, limit: usize) -> Self {
        self.config.max_subscriptions = limit.max(1);
        self
    }

    #[must_use]
    pub fn new(store: std::sync::Arc<dyn SwarmStore>, config: ServiceConfig) -> Self {
        Self {
            store,
            config,
            inner: Mutex::new(ServiceInner::default()),
            seq_lock: AsyncMutex::new(()),
            turn_lock: AsyncMutex::new(()),
        }
    }

    #[must_use]
    pub fn in_memory(config: ServiceConfig) -> Self {
        Self::new(
            std::sync::Arc::new(crate::store::MemorySwarmStore::new()),
            config,
        )
    }

    /// Recorded calls of this fake, in invocation order.
    #[must_use]
    pub fn calls(&self) -> Vec<ServiceCall> {
        self.with_inner(|inner| inner.calls.clone())
    }

    pub(super) fn with_inner<T>(&self, read: impl FnOnce(&mut ServiceInner) -> T) -> T {
        let mut guard: MutexGuard<'_, ServiceInner> =
            self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        read(&mut guard)
    }

    pub(super) fn record(&self, call: ServiceCall) {
        self.with_inner(|inner| inner.calls.push(call));
    }

    pub(super) fn hub_for(&self, logical_id: &str) -> StreamHub {
        self.with_inner(|inner| {
            inner
                .channels
                .entry(logical_id.to_owned())
                .or_insert_with(|| {
                    let (sender, _receiver) =
                        broadcast::channel(self.config.channel_capacity.max(1));
                    let (end, _receiver) = watch::channel(None);
                    StreamHub {
                        sender,
                        tail: Arc::new(AtomicU64::new(0)),
                        end,
                    }
                })
                .clone()
        })
    }

    /// 向会话的实时通道注入一条事件。
    ///
    /// fake 只产生自己模拟的事件；契约测试用它构造 fake 不产生的帧（未知官方
    /// 事件、原始透传帧），验证公共 SSE 的转发契约。
    pub fn broadcast_event(&self, logical_id: &str, event: StreamEvent) {
        self.broadcast(logical_id, event);
    }

    pub(super) fn note_tail(&self, logical_id: &str, seq: u64) {
        let tail = self.with_inner(|inner| {
            inner
                .channels
                .get(logical_id)
                .map(|hub| Arc::clone(&hub.tail))
        });
        if let Some(tail) = tail {
            tail.fetch_max(seq, Ordering::Relaxed);
        }
    }

    pub(super) fn broadcast(&self, logical_id: &str, event: StreamEvent) {
        let sender =
            self.with_inner(|inner| inner.channels.get(logical_id).map(|hub| hub.sender.clone()));
        if let Some(sender) = sender {
            // No receivers is not an error: SSE clients reload from `/items`.
            let _ = sender.send(event);
        }
    }

    pub(super) async fn require_session(
        &self,
        logical_id: &LogicalId,
    ) -> Result<SwarmSessionRow, SwarmError> {
        self.store
            .swarm_get_session(logical_id.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?
            .ok_or_else(|| SwarmError::unknown_agent(logical_id.as_str()))
    }

    pub(super) async fn last_seq(&self, logical_id: &LogicalId) -> Result<u64, SwarmError> {
        self.store
            .swarm_last_seq(logical_id.as_str())
            .await
            .map_err(|error| store_failure("last_seq", error))
    }

    pub(super) async fn session_view(
        &self,
        row: &SwarmSessionRow,
    ) -> Result<SessionView, SwarmError> {
        let last_item_seq = self
            .store
            .swarm_last_seq(&row.logical_id)
            .await
            .map_err(|error| store_failure("last_seq", error))?;
        let mut row = row.clone();
        row.last_item_seq = last_item_seq;
        let active = self.with_inner(|inner| inner.turns.get(&row.logical_id).cloned());
        let turn = active.as_ref().map(|active| TurnView {
            request_id: Some(active.request_id.clone()),
            started_at: Some(active.started_at.clone()),
        });

        let sandbox = match row.environment.kind {
            EnvironmentKind::None => None,
            EnvironmentKind::OpenAiHosted => None,
        };

        let vault_ids =
            crate::service::session_vaults::public_mount(self.store.as_ref(), &row).await;
        Ok(crate::service::project_session_with_error(
            self.store.as_ref(),
            &row,
            turn,
            sandbox,
            Vec::new(),
            vault_ids,
        )
        .await)
    }

    /// Minimal official session snapshot for `agent.session.idle/failed`.
    pub(super) async fn official_session(
        &self,
        logical_id: &LogicalId,
        status: SessionStatus,
        error: Option<String>,
    ) -> Result<OfficialSession, SwarmError> {
        let row = self.require_session(logical_id).await?;
        let vault_ids =
            crate::service::session_vaults::public_mount(self.store.as_ref(), &row).await;
        Ok(OfficialSession::new(
            logical_id.as_str(),
            status,
            unix_from_rfc3339(&row.created_at),
            unix_from_rfc3339(&row.last_activity_at),
            error,
            None,
            None,
        )
        .with_agent(row.agent_resource())
        .with_environment(row.environment.clone().normalized())
        .with_metadata(row.metadata)
        .with_prompt_cache_options(row.prompt_cache_options)
        .with_vault_ids(vault_ids))
    }

    pub(super) async fn view_by_id(
        &self,
        logical_id: &LogicalId,
    ) -> Result<SessionView, SwarmError> {
        let row = self.require_session(logical_id).await?;
        let view = self.session_view(&row).await?;
        // Same retrieve rule as the ACP service: the aggregate is attached on
        // `sessions.retrieve`, while `list` keeps `usage: null`.
        crate::service::usage::with_session_usage(self.store.as_ref(), view).await
    }

    pub(super) fn resolve_model(
        &self,
        requested: Option<&str>,
    ) -> Result<Option<String>, SwarmError> {
        match (self.config.model.as_deref(), requested) {
            (Some(configured), Some(requested)) if configured != requested => Err(SwarmError::new(
                ErrorKind::BadRequest,
                ErrorCode::ModelNotSupported,
                "requested model differs from the deployment model for this actor",
            )
            .with_details(json!({ "configured": configured, "requested": requested }))),
            (Some(configured), _) => Ok(Some(configured.to_owned())),
            (None, Some(requested)) => Ok(Some(requested.to_owned())),
            (None, None) => Ok(None),
        }
    }

    pub(super) async fn set_session_state(
        &self,
        logical_id: &LogicalId,
        state: SessionState,
        last_item_seq: Option<u64>,
    ) -> Result<(), SwarmError> {
        let row = self.require_session(logical_id).await?;
        let update = SwarmSessionUpdate {
            logical_id: logical_id.as_str().to_owned(),
            state,
            last_item_seq: last_item_seq.unwrap_or(row.last_item_seq),
            last_activity_at: peri_time::now_utc_rfc3339(),
        };
        self.store
            .swarm_update_session(update)
            .await
            .map_err(|error| store_failure("update_session", error))
    }

    /// Append one item, allocating `seq` from the store's `MAX(seq)`. A conflict
    /// is retried exactly once; a second conflict is surfaced as `503` and the
    /// session is marked failed (never renumbered silently).
    pub(super) async fn append_item(
        &self,
        logical_id: &LogicalId,
        kind: ItemKind,
        source: ItemSource,
        payload: serde_json::Value,
    ) -> Result<u64, SwarmError> {
        self.append_item_with_id(logical_id, kind, source, payload, None)
            .await
    }

    pub(super) async fn append_item_with_id(
        &self,
        logical_id: &LogicalId,
        kind: ItemKind,
        source: ItemSource,
        payload: serde_json::Value,
        stable_item_id: Option<String>,
    ) -> Result<u64, SwarmError> {
        let (payload, truncated) = ItemView::fit_payload(payload);
        let item_id = stable_item_id.unwrap_or_else(ItemView::new_item_id);
        let created_at = peri_time::now_utc_rfc3339();
        let mut appended_seq = None;

        for attempt in 0..2 {
            let guard = self.seq_lock.lock().await;
            let last = self
                .store
                .swarm_last_seq(logical_id.as_str())
                .await
                .map_err(|error| store_failure("last_seq", error))?;
            let seq = last + 1;
            let row = SwarmItemRow {
                logical_id: logical_id.as_str().to_owned(),
                seq,
                item_id: item_id.clone(),
                kind,
                source: source.clone(),
                payload: payload.clone(),
                created_at: created_at.clone(),
                truncated,
            };
            let result = self.store.swarm_append_item(row).await;
            drop(guard);
            match result {
                Ok(()) => {
                    appended_seq = Some(seq);
                    break;
                }
                Err(StoreError::Conflict(reason)) if attempt == 0 => {
                    tracing::warn!(
                        logical_id = logical_id.as_str(),
                        reason = %reason,
                        "swarm seq conflict; reloading MAX(seq) and retrying once"
                    );
                }
                Err(error) => return Err(store_failure("append_item", error)),
            }
        }

        let Some(seq) = appended_seq else {
            self.set_session_state(logical_id, SessionState::Failed, None)
                .await?;
            return Err(SwarmError::new(
                ErrorKind::Unavailable,
                ErrorCode::SeqConflict,
                "swarm item sequence conflicted twice; session marked failed",
            ));
        };

        self.note_tail(logical_id.as_str(), seq);
        self.set_session_state(logical_id, SessionState::Running, Some(seq))
            .await?;
        let view = ItemView {
            id: item_id.clone(),
            seq,
            item_id: item_id.clone(),
            kind,
            source,
            payload,
            created_at,
            truncated,
        };
        self.broadcast(logical_id.as_str(), StreamEvent::Item(view.clone()));
        self.broadcast_official_item(logical_id, &view).await;
        Ok(seq)
    }

    /// Official frames for message items.
    ///
    /// A user item accepted while no turn is open opens a turn: the session
    /// enters `in_progress`, then `turn.created`, `turn.in_progress` and the
    /// item. Assistant items use the open turn and report completion through the
    /// item, content-part and output-text frames. This fake completes in one
    /// step and has no live chunks, so its live path sends no delta; replay
    /// synthesizes one full-text delta from the completion row.
    pub(super) async fn broadcast_official_item(&self, logical_id: &LogicalId, view: &ItemView) {
        if !view.source.is_root() || view.kind != ItemKind::Message {
            // Thought chunks share the answer's `messageId`; child items have
            // their own source. Neither produces an official item frame.
            return;
        }
        let role = view.payload.get("role").and_then(|role| role.as_str());
        let open_turn = self.with_inner(|inner| {
            inner
                .turns
                .get(logical_id.as_str())
                .map(|turn| turn.turn_id.clone())
        });
        let (turn_id, item, opened) = match role {
            Some("user") => {
                let text = view
                    .payload
                    .get("text")
                    .and_then(|text| text.as_str())
                    .unwrap_or_default();
                let (turn_id, opened) = match open_turn {
                    Some(turn_id) => (turn_id, false),
                    None => (turn_id_for_item(&view.item_id), true),
                };
                (
                    turn_id.clone(),
                    OfficialMessageItem::user(&view.item_id, &turn_id, text),
                    opened,
                )
            }
            Some("assistant") if view.payload.get("complete") == Some(&json!(true)) => {
                let Some(turn_id) = open_turn else {
                    return;
                };
                let text = view
                    .payload
                    .get("text")
                    .and_then(|text| text.as_str())
                    .unwrap_or_default();
                let phase = view
                    .payload
                    .get("phase")
                    .and_then(|phase| phase.as_str())
                    .unwrap_or("final_answer");
                let output_index = u32::try_from(
                    view.payload
                        .get("outputIndex")
                        .and_then(|index| index.as_u64())
                        .unwrap_or(0),
                )
                .unwrap_or(u32::MAX);
                self.broadcast_assistant_item(
                    logical_id,
                    view,
                    &turn_id,
                    text,
                    phase,
                    output_index,
                );
                return;
            }
            _ => return,
        };
        if opened {
            // Align with the actor reader: a missing or unreadable row only
            // suppresses the `session.in_progress` snapshot. The turn frames
            // below stay so the client still sees the terminal state; a
            // fabricated `root` agent would misreport the frozen identity.
            match self
                .official_session(logical_id, SessionStatus::InProgress, None)
                .await
            {
                Ok(session) => self.broadcast(
                    logical_id.as_str(),
                    StreamEvent::Official(OfficialEvent::session_in_progress(&turn_id, session)),
                ),
                Err(error) => tracing::warn!(
                    logical_id = logical_id.as_str(),
                    error = %error,
                    "official session.in_progress snapshot was not readable; omitting the frame"
                ),
            }
            self.broadcast(
                logical_id.as_str(),
                StreamEvent::Official(OfficialEvent::turn_created(
                    logical_id.as_str(),
                    &turn_id,
                    OfficialTurn::new(
                        logical_id.as_str(),
                        &turn_id,
                        TurnStatus::InProgress,
                        crate::domain::official::unix_from_rfc3339(&view.created_at),
                        None,
                    ),
                )),
            );
            self.broadcast(
                logical_id.as_str(),
                StreamEvent::Official(OfficialEvent::turn_in_progress(
                    logical_id.as_str(),
                    &turn_id,
                    OfficialTurn::new(
                        logical_id.as_str(),
                        &turn_id,
                        TurnStatus::InProgress,
                        crate::domain::official::unix_from_rfc3339(&view.created_at),
                        None,
                    ),
                )),
            );
        }
        self.broadcast(
            logical_id.as_str(),
            StreamEvent::Official(OfficialEvent::turn_item_added(
                view.seq,
                logical_id.as_str(),
                &turn_id,
                item,
            )),
        );
    }

    pub(super) fn broadcast_assistant_item(
        &self,
        logical_id: &LogicalId,
        view: &ItemView,
        turn_id: &str,
        text: &str,
        phase: &str,
        output_index: u32,
    ) {
        let message =
            OfficialMessageItem::assistant(&view.item_id, turn_id, text).with_phase(Some(phase));
        for event in [
            OfficialEvent::turn_assistant_item_added(
                &view.item_id,
                logical_id.as_str(),
                turn_id,
                message.clone(),
            ),
            OfficialEvent::turn_content_part_added(
                &view.item_id,
                logical_id.as_str(),
                turn_id,
                output_index,
                text,
            ),
            OfficialEvent::turn_output_text_done(
                view.seq,
                logical_id.as_str(),
                turn_id,
                &view.item_id,
                output_index,
                text,
            ),
            OfficialEvent::turn_content_part_done(
                view.seq,
                logical_id.as_str(),
                turn_id,
                &view.item_id,
                output_index,
                text,
            ),
            OfficialEvent::turn_item_done(
                view.seq,
                logical_id.as_str(),
                turn_id,
                output_index,
                message,
            ),
        ] {
            self.broadcast(logical_id.as_str(), StreamEvent::Official(event));
        }
    }

    /// Persist one accepted user input as a single-frame `message` item.
    ///
    /// Mirrors the actor: `inputId` keys the item identity and the frame has no
    /// `complete` flag, so it never terminates an assistant replay.
    pub(super) async fn record_user_input(
        &self,
        logical_id: &LogicalId,
        input_id: Option<&str>,
        text: &str,
    ) -> Result<(u64, String), SwarmError> {
        let mut payload = json!({ "role": "user", "text": text });
        if let Some(input_id) = input_id {
            payload["inputId"] = json!(input_id);
        }
        let item_id = input_id
            .map(|input_id| format!("itim_input_{input_id}"))
            .unwrap_or_else(ItemView::new_item_id);
        let seq = self
            .append_item_with_id(
                logical_id,
                ItemKind::Message,
                ItemSource::root(),
                payload,
                Some(item_id.clone()),
            )
            .await?;
        Ok((seq, item_id))
    }

    /// Persist the turn row. `created_at` stays the opening value across the
    /// terminal write.
    pub(super) async fn persist_turn(&self, row: SwarmTurnRow) -> Result<(), SwarmError> {
        self.store
            .swarm_upsert_turn(row)
            .await
            .map_err(|error| store_failure("upsert_turn", error))
    }

    pub(super) async fn fail_turn(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
        turn_id: &str,
        error: &SwarmError,
    ) {
        let active = self.with_inner(|inner| inner.turns.remove(logical_id.as_str()));
        let created_at = active.map_or_else(unix_now, |active| active.created_at);
        if let Err(update_error) = self
            .persist_turn(SwarmTurnRow {
                logical_id: logical_id.as_str().to_owned(),
                turn_id: turn_id.to_owned(),
                status: TurnStatus::Failed,
                created_at,
                started_at: Some(created_at),
                completed_at: Some(unix_now()),
                error: Some(json!({ "code": "internal_error", "message": error.message() })),
                usage: None,
                subagent_id: None,
            })
            .await
        {
            tracing::warn!(
                logical_id = logical_id.as_str(),
                error = %update_error,
                "failed to persist the failed turn row"
            );
        }
        if let Err(update_error) = self
            .set_session_state(logical_id, SessionState::Failed, None)
            .await
        {
            tracing::warn!(
                logical_id = logical_id.as_str(),
                error = %update_error,
                "failed to persist failed session state"
            );
        }
        self.broadcast(
            logical_id.as_str(),
            StreamEvent::Turn(TurnEvent::failed(
                request_id,
                turn_id,
                -32603,
                error.message(),
            )),
        );
        let failed_turn = OfficialTurn::new(
            logical_id.as_str(),
            turn_id,
            TurnStatus::Failed,
            created_at,
            Some(unix_now()),
        )
        .with_error(Some(error.message().to_owned()));
        self.broadcast(
            logical_id.as_str(),
            StreamEvent::Official(OfficialEvent::turn_failed(
                logical_id.as_str(),
                turn_id,
                failed_turn,
            )),
        );
        self.broadcast(
            logical_id.as_str(),
            StreamEvent::Official(OfficialEvent::error(
                turn_id,
                logical_id.as_str(),
                error.message(),
            )),
        );
        match self
            .official_session(
                logical_id,
                SessionStatus::Failed,
                Some(error.message().to_owned()),
            )
            .await
        {
            Ok(session) => self.broadcast(
                logical_id.as_str(),
                StreamEvent::Official(OfficialEvent::session_failed(turn_id, session)),
            ),
            Err(read_error) => tracing::warn!(
                logical_id = logical_id.as_str(),
                error = %read_error,
                "official session.failed snapshot was not readable"
            ),
        }
    }

    pub(super) async fn run_turn(
        &self,
        logical_id: &LogicalId,
        text: &str,
        turn_id: &str,
    ) -> Result<u64, SwarmError> {
        let _turn = self.turn_lock.lock().await;
        let active = ActiveTurn {
            request_id: Uuid::now_v7().to_string(),
            turn_id: turn_id.to_owned(),
            started_at: peri_time::now_utc_rfc3339(),
            created_at: unix_now(),
        };
        let request_id = &active.request_id;
        let created_at = active.created_at;
        self.with_inner(|inner| {
            inner
                .turns
                .insert(logical_id.as_str().to_owned(), active.clone());
        });
        self.set_session_state(logical_id, SessionState::Running, None)
            .await?;
        if let Err(error) = self
            .persist_turn(SwarmTurnRow {
                logical_id: logical_id.as_str().to_owned(),
                turn_id: turn_id.to_owned(),
                status: TurnStatus::InProgress,
                created_at,
                started_at: Some(created_at),
                completed_at: None,
                error: None,
                usage: None,
                subagent_id: None,
            })
            .await
        {
            // No official frame was published for this attempt yet; clear the
            // slot so the session is not wedged on a turn nobody can observe.
            self.with_inner(|inner| {
                inner.turns.remove(logical_id.as_str());
            });
            let _ = self
                .set_session_state(logical_id, SessionState::Failed, None)
                .await;
            return Err(error);
        }
        self.broadcast(
            logical_id.as_str(),
            StreamEvent::Turn(TurnEvent::started(request_id.clone(), turn_id)),
        );

        let payload = json!({
            "role": "assistant",
            "messageId": format!("msg_{}", Uuid::now_v7()),
            "text": format!("fake-echo: {text}"),
            "complete": true,
            // The fake turn has exactly one assistant message: it is the final
            // answer and output 0. Persisting both keeps live and replay equal.
            "phase": "final_answer",
            "outputIndex": 0,
        });
        let seq = match self
            .append_item(logical_id, ItemKind::Message, ItemSource::root(), payload)
            .await
        {
            Ok(seq) => seq,
            Err(error) => {
                self.fail_turn(logical_id, request_id, turn_id, &error)
                    .await;
                return Err(error);
            }
        };

        if self.config.turn_policy == TurnPolicy::Immediate {
            self.with_inner(|inner| inner.turns.remove(logical_id.as_str()));
            self.finish_turn(logical_id, active, TurnStatus::Completed, "end_turn", seq)
                .await?;
        }
        Ok(seq)
    }

    pub(super) async fn finish_turn(
        &self,
        logical_id: &LogicalId,
        active: ActiveTurn,
        status: TurnStatus,
        stop_reason: &str,
        last_seq: u64,
    ) -> Result<(), SwarmError> {
        let ActiveTurn {
            request_id,
            turn_id,
            created_at,
            ..
        } = active;
        let completed_at = Some(unix_now());
        if let Err(error) = self
            .persist_turn(SwarmTurnRow {
                logical_id: logical_id.as_str().to_owned(),
                turn_id: turn_id.clone(),
                status,
                created_at,
                started_at: Some(created_at),
                completed_at,
                error: None,
                usage: None,
                subagent_id: None,
            })
            .await
        {
            tracing::warn!(logical_id = logical_id.as_str(), error = %error, "failed to persist the terminal turn row");
        }
        self.set_session_state(logical_id, SessionState::Idle, Some(last_seq))
            .await?;
        self.broadcast(
            logical_id.as_str(),
            StreamEvent::Turn(TurnEvent::completed(request_id, &turn_id, stop_reason)),
        );
        let completed_turn = OfficialTurn::new(
            logical_id.as_str(),
            &turn_id,
            status,
            created_at,
            completed_at,
        );
        self.broadcast(
            logical_id.as_str(),
            StreamEvent::Official(OfficialEvent::turn_completed(
                logical_id.as_str(),
                &turn_id,
                completed_turn,
            )),
        );
        match self
            .official_session(logical_id, SessionStatus::Idle, None)
            .await
        {
            Ok(session) => self.broadcast(
                logical_id.as_str(),
                StreamEvent::Official(OfficialEvent::session_idle(&turn_id, session)),
            ),
            Err(read_error) => tracing::warn!(
                logical_id = logical_id.as_str(), error = %read_error, "official session.idle snapshot was not readable"
            ),
        }
        Ok(())
    }

    pub(super) async fn cancel_turn(
        &self,
        logical_id: &LogicalId,
        request_id: &str,
    ) -> Result<(), SwarmError> {
        let _turn = self.turn_lock.lock().await;
        let last_seq = self.last_seq(logical_id).await?;
        let active = self.with_inner(|inner| {
            let id = logical_id.as_str();
            if inner
                .turns
                .get(id)
                .is_some_and(|active| active.request_id == request_id)
            {
                inner.turns.remove(id)
            } else {
                None
            }
        });
        if let Some(active) = active {
            self.finish_turn(
                logical_id,
                active,
                TurnStatus::Cancelled,
                "cancelled",
                last_seq,
            )
            .await?;
        }
        Ok(())
    }

    /// Persist the create's initial input and either run it or leave it
    /// accepted-but-not-started. The fake never returns an execution handle.
    pub(super) async fn accept_initial_turn(
        &self,
        logical_id: &LogicalId,
        text: &str,
        input_id: Option<&str>,
        defer: bool,
    ) -> Result<(), SwarmError> {
        let (_, item_id) = match input_id {
            Some(input_id) => {
                let submission = InputSubmission {
                    input_id: input_id.to_owned(),
                    kind: InputKind::User,
                    mode: InputMode::Turn,
                    text: Some(text.to_owned()),
                    attachments: Vec::new(),
                    plugin_selections: Vec::new(),
                    original_draft: None,
                };
                let fingerprint = submission.fingerprint();
                if let Some(existing) = self
                    .store
                    .swarm_get_input(logical_id.as_str(), input_id)
                    .await
                    .map_err(|error| store_failure("get_input", error))?
                {
                    if existing.fingerprint != fingerprint {
                        return Err(SwarmError::input_conflict(input_id));
                    }
                    return Ok(());
                }
                let receipt = SwarmInputRow {
                    logical_id: logical_id.as_str().to_owned(),
                    input_id: input_id.to_owned(),
                    fingerprint: fingerprint.clone(),
                    state: InputState::Accepted,
                    created_at: peri_time::now_utc_rfc3339(),
                };
                match self.store.swarm_put_input(receipt).await {
                    Ok(InputPut::Inserted) => {}
                    Ok(InputPut::Existing(existing)) => {
                        if existing.fingerprint != fingerprint {
                            return Err(SwarmError::input_conflict(input_id));
                        }
                        return Ok(());
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "swarm input receipt write failed");
                        return Err(SwarmError::queue_unavailable("put_input"));
                    }
                }
                self.record_user_input(logical_id, Some(input_id), text)
                    .await?
            }
            None => self.record_user_input(logical_id, None, text).await?,
        };
        let turn_id = turn_id_for_item(&item_id);
        if defer && self.config.turn_policy == super::TurnPolicy::Deferred {
            return Ok(());
        }
        self.run_turn(logical_id, text, &turn_id).await?;
        Ok(())
    }

    /// Backlog for a subscription. A tail subscription has no backlog and is
    /// answered without reading the session row (the real actor has the same
    /// rule, so `stream:true` create works before the row exists). An explicit
    /// cursor still requires a known session.
    pub(super) async fn replay_after(
        &self,
        logical_id: &LogicalId,
        start: EventCursor,
    ) -> Result<Vec<StreamEvent>, SwarmError> {
        if start.cursor().is_none() {
            return Ok(Vec::new());
        }
        let session = self.require_session(logical_id).await?;
        let live_open_turn = self.with_inner(|inner| inner.turns.contains_key(logical_id.as_str()));
        crate::service::replay_backlog(self.store.as_ref(), &session, start, live_open_turn).await
    }
}
