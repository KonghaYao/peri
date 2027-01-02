use super::*;
use crate::store::StoreError;

impl ItemLog {
    pub(super) fn stage_item(&self, item: ProjectedItem, staged: &mut StagedItems) {
        if self.is_retired() {
            return;
        }
        if let Some((key, message_id, text)) = stream_parts(&item) {
            let created_at = peri_time::now_utc_rfc3339();
            let (delta, official) = {
                let mut state = self.state.lock();
                if state.closed.contains(&key) {
                    tracing::debug!(
                        logical_id = %self.logical_id,
                        agent_id = %key.0,
                        message_id = %key.1,
                        kind = key.2,
                        "dropping a chunk whose stream was already flushed by its turn terminal"
                    );
                    return;
                }
                let item_id = state
                    .identities
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(ItemView::new_item_id);
                state.identities.insert(key.clone(), item_id.clone());
                // Only a root assistant message is an official output. The
                // turn must have actually started: recovered root text shares
                // the stream shape but has no gateway turn to name.
                let owned = state.owns_attempt_frames();
                let official_output = owned
                    && state.turn_id.is_some()
                    && item.kind == ItemKind::Message
                    && item.source.is_root();
                let turn_id = state.turn_id.clone();
                if !state.text_streams(owned).contains_key(&key) {
                    let order = state.stream_order;
                    state.stream_order = order.saturating_add(1);
                    let output_index = if official_output {
                        let index = state.next_output_index;
                        state.next_output_index = index.saturating_add(1);
                        Some(index)
                    } else {
                        None
                    };
                    state.text_streams(owned).insert(
                        key.clone(),
                        MessageStream {
                            kind: item.kind,
                            item_id: item_id.clone(),
                            text: String::new(),
                            order,
                            output_index,
                            chunks: 0,
                            live_broadcast: false,
                        },
                    );
                }
                let stream = state
                    .text_streams(owned)
                    .get_mut(&key)
                    .expect("the stream was inserted above");
                stream.text.push_str(&text);
                stream.chunks = stream.chunks.saturating_add(1);
                let chunk = stream.chunks;
                let output_index = stream.output_index;
                let official = match (official_output, turn_id, output_index) {
                    (true, Some(turn_id), Some(output_index)) => {
                        let mut events = Vec::with_capacity(if chunk == 1 { 3 } else { 1 });
                        if chunk == 1 {
                            // The item is introduced before its first text
                            // delta; the completion row will only close it.
                            events.extend(OfficialEvent::assistant_start(
                                &item_id,
                                &self.logical_id,
                                &turn_id,
                                output_index,
                            ));
                        }
                        events.push(OfficialEvent::turn_output_text_delta_live(
                            &item_id,
                            chunk,
                            &self.logical_id,
                            &turn_id,
                            output_index,
                            &text,
                        ));
                        events
                    }
                    _ => Vec::new(),
                };
                // Deltas keep the `messageId` so a client that joins mid-stream
                // can associate a chunk with the merged item. `role` lets it
                // filter assistant frames without assuming a kind.
                let delta = ItemDelta {
                    id: item_id.clone(),
                    item_id,
                    kind: item.kind,
                    source: item.source,
                    payload: json!({
                        "role": "assistant",
                        "messageId": message_id,
                        "text": text,
                        "delta": true,
                    }),
                    created_at,
                };
                (delta, official)
            };
            staged.entries.push(StagedEntry::Chunk { delta, official });
            return;
        }
        staged.entries.push(StagedEntry::Item {
            projected: item,
            item_id: None,
        });
    }

    /// Persist the durable entries, then publish every entry in host order.
    ///
    /// Durable rows go in one batched write; the broadcast pass runs afterwards
    /// in the order the host emitted the entries, so a delta and the item that
    /// follows it keep their relative order on the live stream. A failed group
    /// only skips its own rows: the deltas and the other groups are still
    /// published (their text is already in memory), and the failure is reported
    /// once.
    pub(super) async fn flush_staged(&self, staged: &mut StagedItems) {
        if staged.entries.is_empty() {
            return;
        }
        let entries = std::mem::take(&mut staged.entries);
        if self.is_retired() {
            // 已退役代次的文本没有 durable 归属，也不得进入保留的 hub。
            return;
        }
        // Entry index of each durable item, in `items` order.
        let mut durable_entries = Vec::new();
        let mut items = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            if let StagedEntry::Item { projected, item_id } = entry {
                durable_entries.push(index);
                items.push((projected.clone(), item_id.clone()));
            }
        }
        let mut committed = BTreeMap::new();
        let result = if items.is_empty() {
            Ok(())
        } else {
            let keyed = durable_entries
                .iter()
                .copied()
                .zip(items)
                .map(|(entry_index, (item, item_id))| (entry_index, item, item_id))
                .collect();
            self.append_items_tracked(keyed, ProgressWrite::WhileTurnOpen, &mut committed)
                .await
        };
        for (index, entry) in entries.into_iter().enumerate() {
            match entry {
                StagedEntry::Chunk { delta, official } => {
                    let key = delta_stream_key(&delta);
                    let mut state = self.state.lock();
                    if key.as_ref().is_some_and(|key| state.closed.contains(key)) {
                        drop(state);
                        tracing::debug!(
                            logical_id = %self.logical_id,
                            item_id = %delta.item_id,
                            "dropping a staged delta whose stream closed before the broadcast"
                        );
                        continue;
                    }
                    // 同步发送和引入标记必须与终态取走 stream 互斥，不能在锁中等待。
                    self.broadcast(StreamEvent::Delta(delta));
                    let mut introduced = false;
                    for event in official {
                        let added = matches!(event, OfficialEvent::TurnItemAdded { .. });
                        if self.channel.send(StreamEvent::Official(event)).is_ok() && added {
                            introduced = true;
                        }
                    }
                    if introduced {
                        if let Some(stream) = key.and_then(|key| state.streams.get_mut(&key)) {
                            stream.live_broadcast = true;
                        }
                    }
                }
                StagedEntry::Item { .. } => {
                    if let Some(view) = committed.get(&index) {
                        self.publish(view);
                    }
                }
            }
        }
        if let Err(error) = result {
            self.report_append_failure("item", error).await;
        }
    }

    /// Append and publish one item (completion flushes; single-frame paths).
    pub(super) async fn push_item(&self, item: ProjectedItem) {
        let mut staged = StagedItems::default();
        self.stage_item(item, &mut staged);
        self.flush_staged(&mut staged).await;
    }

    pub(super) async fn append_item(
        &self,
        item: ProjectedItem,
        stable_item_id: Option<String>,
    ) -> Result<u64, SwarmError> {
        Ok(self
            .append_one(item, stable_item_id, ProgressWrite::WhileTurnOpen)
            .await?
            .seq)
    }

    /// Append a projected item and mark the session running (acceptance path).
    pub(super) async fn append_starting_item(
        &self,
        item: ProjectedItem,
        stable_item_id: Option<String>,
    ) -> Result<u64, SwarmError> {
        Ok(self
            .append_one(item, stable_item_id, ProgressWrite::Running)
            .await?
            .seq)
    }

    /// Persist one item, then publish it: the write is the precondition of the
    /// frame, so no client can observe an item `/items` cannot return.
    pub(super) async fn append_one(
        &self,
        item: ProjectedItem,
        stable_item_id: Option<String>,
        progress: ProgressWrite,
    ) -> Result<ItemView, SwarmError> {
        let mut committed = BTreeMap::new();
        self.append_items_tracked(vec![(0, item, stable_item_id)], progress, &mut committed)
            .await?;
        let view = committed.into_values().next().ok_or_else(|| {
            SwarmError::new(
                ErrorKind::Unavailable,
                ErrorCode::SeqConflict,
                "swarm item append committed no row",
            )
        })?;
        self.publish(&view);
        Ok(view)
    }

    /// Persist a run of items with consecutive seqs in one store write.
    ///
    /// Every group is attempted even when an earlier one fails. An item whose
    /// payload exceeds the store budget sits alone in its group (see
    /// [`Self::batch_end`]), so one rejected row must not discard the rest of
    /// the run; the first failure is reported once the remaining groups have
    /// been tried.
    ///
    /// `items` is keyed by the caller so `committed` can hand each durable item
    /// back in a form the caller publishes in its own order (a staged flush maps
    /// keys back to entry positions). Nothing is broadcast here.
    pub(super) async fn append_items_tracked(
        &self,
        items: Vec<(usize, ProjectedItem, Option<String>)>,
        progress: ProgressWrite,
        committed: &mut BTreeMap<usize, ItemView>,
    ) -> Result<(), SwarmError> {
        if items.is_empty() {
            return Ok(());
        }
        if self.is_retired() {
            return Err(SwarmError::new(
                ErrorKind::Unavailable,
                ErrorCode::QueueUnavailable,
                "the item log belongs to a retired host generation",
            )
            .with_details(json!({ "operation": "retired_item_log" })));
        }
        let created_at = peri_time::now_utc_rfc3339();
        let mut keys = Vec::with_capacity(items.len());
        let prepared: Vec<PreparedItem> = items
            .into_iter()
            .map(|(key, item, stable_item_id)| {
                keys.push(key);
                let item_id = stable_item_id.unwrap_or_else(ItemView::new_item_id);
                let (payload, truncated) = ItemView::fit_payload(item.payload);
                if truncated {
                    // One merged row is the whole item: truncation loses the
                    // text a sequence of chunk rows used to keep partially.
                    tracing::warn!(
                        logical_id = %self.logical_id,
                        item_id = %item_id,
                        kind = item.kind.as_str(),
                        "swarm item payload exceeds MAX_PAYLOAD_BYTES; the row is stored as the truncation marker"
                    );
                }
                let payload_bytes = serde_json::to_vec(&payload).map_or(0, |bytes| bytes.len());
                PreparedItem {
                    kind: item.kind,
                    source: item.source,
                    payload,
                    truncated,
                    item_id,
                    payload_bytes,
                }
            })
            .collect();
        let mut first_error = None;
        let mut start = 0;
        while start < prepared.len() {
            let end = Self::batch_end(&prepared, start);
            let group = &prepared[start..end];
            let payload_bytes: usize = group.iter().map(|item| item.payload_bytes).sum();
            let largest = group
                .iter()
                .map(|item| item.payload_bytes)
                .max()
                .unwrap_or(0);
            tracing::debug!(
                logical_id = %self.logical_id,
                rows = group.len(),
                payload_bytes,
                largest_row_bytes = largest,
                "append_items group"
            );
            match self.append_group(group, &created_at, progress).await {
                Ok(views) => committed.extend(
                    views
                        .into_iter()
                        .enumerate()
                        .map(|(offset, view)| (keys[start + offset], view)),
                ),
                Err(error) => first_error = first_error.or(Some(error)),
            }
            start = end;
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// End index of the group that starts at `start`.
    ///
    /// One durable write must stay under the store's per-request budget: an
    /// item's fitted payload alone can reach 1 MiB, so the batch stays below
    /// [`APPEND_BATCH_BYTES`]. A group always takes at least one item so an
    /// oversized item still fails on its own rather than stalling.
    pub(super) fn batch_end(prepared: &[PreparedItem], start: usize) -> usize {
        let mut end = start + 1;
        let mut bytes = prepared[start].payload_bytes + APPEND_ROW_OVERHEAD;
        while end < prepared.len()
            && bytes + prepared[end].payload_bytes + APPEND_ROW_OVERHEAD <= APPEND_BATCH_BYTES
        {
            bytes += prepared[end].payload_bytes + APPEND_ROW_OVERHEAD;
            end += 1;
        }
        end
    }

    /// Persist one group of items with consecutive seqs.
    ///
    /// The returned views carry the assigned `seq`s; broadcasting is the
    /// caller's job, so a batch can publish in host order after every durable
    /// group it owns.
    pub(super) async fn append_group(
        &self,
        prepared: &[PreparedItem],
        created_at: &str,
        progress: ProgressWrite,
    ) -> Result<Vec<ItemView>, SwarmError> {
        let mut appended: Option<Vec<u64>> = None;

        for attempt in 0..2 {
            // Held through the commit **and** the cache update below: an
            // append that reloaded `MAX(seq)` in the gap between the commit and
            // the cache write could otherwise be overwritten by a stale value,
            // costing the next writer a second conflict and its items.
            let _guard = self.seq_lock.lock().await;
            let last = self.next_seq().await?;
            let rows: Vec<SwarmItemRow> = prepared
                .iter()
                .enumerate()
                .map(|(index, item)| SwarmItemRow {
                    logical_id: self.logical_id.clone(),
                    seq: last + 1 + index as u64,
                    item_id: item.item_id.clone(),
                    kind: item.kind,
                    source: item.source.clone(),
                    payload: item.payload.clone(),
                    created_at: created_at.to_owned(),
                    truncated: item.truncated,
                })
                .collect();
            let write_progress = match progress {
                ProgressWrite::Running => true,
                ProgressWrite::WhileTurnOpen | ProgressWrite::Completion => {
                    self.state.lock().owns_attempt_frames()
                }
            };
            let update = write_progress.then(|| SwarmSessionUpdate {
                logical_id: self.logical_id.clone(),
                state: SessionState::Running,
                last_item_seq: last + rows.len() as u64,
                last_activity_at: created_at.to_owned(),
            });
            match self.store.swarm_append_items(&rows, update.clone()).await {
                Ok(()) => {}
                Err(error @ StoreError::Unavailable(_))
                    if progress == ProgressWrite::Completion =>
                {
                    // A lost COMMIT reply must never enter the seq-rebase path.
                    self.state.lock().next_seq = None;
                    self.reconcile_completion(last, &rows, update, error)
                        .await?;
                }
                Err(StoreError::Conflict(reason)) if attempt == 0 => {
                    tracing::warn!(
                        logical_id = %self.logical_id,
                        reason = %reason,
                        "swarm seq conflict; reloading MAX(seq) and retrying once"
                    );
                    self.state.lock().next_seq = None;
                    continue;
                }
                Err(error) => return Err(store_failure("append_items", error)),
            }
            let end = last + rows.len() as u64;
            self.state.lock().next_seq = Some(end);
            appended = Some(((last + 1)..=end).collect());
            break;
        }

        let Some(seqs) = appended else {
            self.update_state_quiet(SessionState::Failed).await;
            return Err(SwarmError::new(
                ErrorKind::Unavailable,
                ErrorCode::SeqConflict,
                "swarm item sequence conflicted twice; session marked failed",
            ));
        };

        // Persisted before the broadcast: a heartbeat may report this seq
        // before a viewer has rendered the item, which is the intended
        // "session progressed" meaning. The frames are emitted by the caller
        // (`flush_staged`/`append_one`) so a batch can publish in host order.
        if let Some(last_seq) = seqs.last() {
            self.tail.fetch_max(*last_seq, Ordering::Relaxed);
        }
        Ok(seqs
            .iter()
            .zip(prepared)
            .map(|(seq, item)| ItemView {
                id: item.item_id.clone(),
                seq: *seq,
                item_id: item.item_id.clone(),
                kind: item.kind,
                source: item.source.clone(),
                payload: item.payload.clone(),
                created_at: created_at.to_owned(),
                truncated: item.truncated,
            })
            .collect())
    }

    /// The caller still holds seq_lock. Both writes use the original primary
    /// keys, so a delayed first commit and the retry cannot create two reports.
    async fn reconcile_completion(
        &self,
        last: u64,
        rows: &[SwarmItemRow],
        update: Option<SwarmSessionUpdate>,
        error: StoreError,
    ) -> Result<(), SwarmError> {
        tracing::warn!(
            logical_id = %self.logical_id, after = last, rows = rows.len(), %error,
            "checking durable completion before redelivery"
        );
        if self.completion_persisted(last, rows).await? {
            return Ok(());
        }
        if self.is_retired() {
            return Err(store_failure("append_items", error));
        }
        if let Err(retry) = self.store.swarm_append_items(rows, update).await {
            let failure = store_failure("retry_completion", retry);
            if !self.completion_persisted(last, rows).await? {
                return Err(failure);
            }
        }
        Ok(())
    }

    /// An item ID alone cannot prove that the original text was delivered.
    /// A partial or different run at these seqs cannot be safely replayed.
    async fn completion_persisted(
        &self,
        last: u64,
        rows: &[SwarmItemRow],
    ) -> Result<bool, SwarmError> {
        let stored = self
            .store
            .swarm_items_after(&self.logical_id, last, rows.len() as u32)
            .await
            .map_err(|error| store_failure("verify_completion", error))?;
        if stored.is_empty() {
            return Ok(false);
        }
        if stored != rows {
            return Err(SwarmError::new(
                ErrorKind::Unavailable,
                ErrorCode::SeqConflict,
                "swarm completion differs from the stored output group",
            ));
        }
        Ok(true)
    }

    pub(super) async fn report_append_failure(&self, operation: &'static str, error: SwarmError) {
        self.log_append_failure(operation, &error);
        self.update_state_quiet(SessionState::Failed).await;
    }

    /// Report a store rejection without touching the session state.
    ///
    /// The completion flush uses this and leaves the state to its caller: the
    /// terminal outcome decides `idle`/`failed`, so a cancelled turn whose
    /// completion row was lost still ends cancelled with an idle session.
    pub(super) fn log_append_failure(&self, operation: &'static str, error: &SwarmError) {
        tracing::warn!(
            logical_id = %self.logical_id,
            operation,
            error = %error,
            "swarm item was not persisted; it is not broadcast either"
        );
    }

    pub(super) async fn set_session_state(
        &self,
        state: SessionState,
        last_item_seq: Option<u64>,
    ) -> Result<(), SwarmError> {
        // Serialized with item appends: an append decides whether to write
        // `running` and commits that decision under `seq_lock`, so the closing
        // `idle`/`failed` write takes the same lock. Otherwise a progress write
        // decided while the turn was open could land after the terminal and
        // leave the session `running` with no active turn.
        let _guard = self.seq_lock.lock().await;
        let last = match last_item_seq {
            Some(seq) => seq,
            None => self
                .store
                .swarm_last_seq(&self.logical_id)
                .await
                .map_err(|error| store_failure("last_seq", error))?,
        };
        self.store
            .swarm_update_session(SwarmSessionUpdate {
                logical_id: self.logical_id.clone(),
                state,
                last_item_seq: last,
                last_activity_at: peri_time::now_utc_rfc3339(),
            })
            .await
            .map_err(|error| store_failure("update_session", error))
    }

    pub(super) async fn update_state_quiet(&self, state: SessionState) {
        if let Err(error) = self.set_session_state(state, None).await {
            tracing::warn!(
                logical_id = %self.logical_id,
                error = %error,
                "swarm session state update failed"
            );
        }
    }

    pub(super) fn broadcast(&self, event: StreamEvent) {
        if self.is_retired() {
            // 旧代次的事件不得混入下一个宿主的订阅。
            return;
        }
        // No receivers is not an error: clients reload from `/items`.
        let _ = self.channel.send(event);
    }

    pub(super) async fn settle(&self) {
        let deadline = Instant::now() + INGEST_SETTLE_LIMIT;
        loop {
            let before = self.state.lock().ingested;
            tokio::time::sleep(INGEST_SETTLE_WINDOW).await;
            let after = self.state.lock().ingested;
            if after == before || Instant::now() >= deadline {
                return;
            }
        }
    }
}
