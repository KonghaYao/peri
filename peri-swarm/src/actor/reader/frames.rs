use super::*;

impl ItemLog {
    pub(super) fn publish(&self, view: &ItemView) {
        self.publish_completion(view, true);
    }

    /// Broadcast a completion row, optionally re-announcing its item.
    ///
    /// A row whose live chunks reached subscribers already sent
    /// `item.added`/`content_part.added` at the first chunk, so only the done
    /// frames remain. A row without a live chunk keeps the original sequence.
    pub(super) fn publish_completion(&self, view: &ItemView, emit_added: bool) {
        self.broadcast(StreamEvent::Item(view.clone()));
        for event in self.official_frames(view, emit_added) {
            self.broadcast(StreamEvent::Official(event));
        }
    }

    /// Write one merged `complete: true` row per non-empty text stream.
    ///
    /// `turn_id` names the turn whose official item frames the flush publishes;
    /// `None` for recovered root output, which has no gateway turn (no
    /// `phase`/`outputIndex`, no official frames, and `payload.recovered = true`
    /// so replay never attaches the row to a turn). All rows go in one store
    /// batch, so a turn terminal costs one write per store group instead of one
    /// per stream.
    ///
    /// A partly failed batch keeps its committed groups: they are broadcast
    /// before the failure is reported. The error is returned so the caller can
    /// fail a non-cancelled turn instead of ending "successful but without
    /// text"; nothing is retried here. The failure is only logged: the session
    /// state follows the caller's terminal, so a cancelled turn still returns
    /// to idle instead of being marked failed by a lost group.
    ///
    /// Only root `Message` streams compete for `outputIndex` and the
    /// final-answer phase: thought streams (same `messageId` as the answer) and
    /// child agents are persisted as custom items but never become official
    /// outputs.
    pub(super) async fn flush_streams(
        &self,
        streams: BTreeMap<StreamKey, MessageStream>,
        turn_id: Option<&str>,
    ) -> Result<(), SwarmError> {
        let mut streams: Vec<_> = streams
            .into_iter()
            .filter(|(_, stream)| !stream.text.is_empty())
            .map(|(key, stream)| (stream.order, key, stream))
            .collect();
        if streams.is_empty() {
            return Ok(());
        }
        // Arrival order: a turn that interleaved two messages still reports
        // them in output order, exactly as the first persisted chunk seq did.
        streams.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        let root_messages = if turn_id.is_some() {
            streams
                .iter()
                .filter(|(_, (agent_id, _, _), stream)| {
                    agent_id.as_str() == "root" && stream.kind == ItemKind::Message
                })
                .count()
        } else {
            0
        };
        let mut root_message_index = 0usize;
        let mut items = Vec::with_capacity(streams.len());
        for (_, (agent_id, message_id, _), stream) in streams {
            let MessageStream {
                kind,
                item_id,
                text,
                order: _,
                output_index,
                chunks: _,
                live_broadcast,
            } = stream;
            let root_message = turn_id.is_some() && agent_id == "root" && kind == ItemKind::Message;
            let mut payload = json!({
                "role": "assistant",
                "messageId": message_id,
                "text": text,
                "complete": true,
            });
            if turn_id.is_none() {
                // Recovered root output belongs to no gateway turn. The marker
                // is the replay-side contract: `service::classify_row` treats
                // such a row as a custom item, so it neither opens nor extends
                // the turn that happened to precede it (`design §4.2`).
                payload["recovered"] = json!(true);
            }
            if root_message {
                payload["phase"] = json!(if root_message_index + 1 == root_messages {
                    "final_answer"
                } else {
                    "commentary"
                });
                // The same in-memory index the first live chunk announced; a
                // stream opened before this index existed falls back to flush
                // order so old in-flight turns still persist a valid payload.
                payload["outputIndex"] = json!(output_index.unwrap_or(root_message_index as u32));
                root_message_index += 1;
            }
            items.push((
                ProjectedItem {
                    kind,
                    source: ItemSource {
                        agent_id,
                        task_id: None,
                    },
                    payload,
                },
                Some(item_id),
                live_broadcast,
            ));
        }
        let keyed = items
            .iter()
            .enumerate()
            .map(|(index, (item, item_id, _))| (index, item.clone(), item_id.clone()))
            .collect();
        let mut committed = BTreeMap::new();
        let result = self
            .append_items_tracked(keyed, ProgressWrite::WhileTurnOpen, &mut committed)
            .await;
        // Broadcast every committed group first: one rejected store group must
        // not hide the rows of the same flush that are already durable.
        for (index, view) in committed {
            if turn_id.is_some() {
                // A stream whose chunks reached subscribers already announced
                // its item; only close it now. Without a live chunk (for
                // example all chunks were dropped by a closing terminal), keep
                // the original added-then-done sequence.
                let emit_added = items.get(index).is_none_or(|(_, _, live)| !live);
                self.publish_completion(&view, emit_added);
            } else {
                // Recovered text has no turn: the row is readable from
                // `/items`, but no `turn.item.added` may name a turn that never
                // opened.
                self.broadcast(StreamEvent::Item(view));
            }
        }
        if let Err(error) = result {
            self.log_append_failure("completion_items", &error);
            return Err(error);
        }
        Ok(())
    }

    /// Last persisted seq, read from the store only when the cache is cold.
    pub(super) async fn next_seq(&self) -> Result<u64, SwarmError> {
        if let Some(seq) = self.state.lock().next_seq {
            return Ok(seq);
        }
        let last = self
            .store
            .swarm_last_seq(&self.logical_id)
            .await
            .map_err(|error| store_failure("last_seq", error))?;
        let mut state = self.state.lock();
        // A concurrent appender under the same `seq_lock` cannot interleave, so
        // the store value is still the cache's missing entry rather than a
        // value to overwrite.
        state.next_seq = Some(last);
        Ok(last)
    }

    /// Official frames one persisted message frame implies.
    ///
    /// Only the root agent's assistant `Message` items become official items.
    /// Thought chunks share the answer's `messageId`, and child agents have
    /// their own `source.agent_id`; both stay on the gateway's custom `item`
    /// surface and never enter `turn.item.added`/`item.done`.
    ///
    /// A user item opens a turn when none is open, but the opening turn's
    /// `turn.created`/`turn.item.added` frames are deferred to
    /// [`Self::begin_turn`]: acceptance must not publish a turn that may never
    /// run. A user item that arrives while a turn is open is a steer and is
    /// published against that turn immediately. Assistant deltas are skipped;
    /// only the final `complete:true` frame is the item the SDK consumes.
    ///
    /// `emit_added` is false when the first live chunk already announced the
    /// assistant item and its content part: the completion then only closes
    /// them. User, tool and recovered rows are unaffected.
    pub(super) fn official_frames(&self, view: &ItemView, emit_added: bool) -> Vec<OfficialEvent> {
        if !view.source.is_root() || view.kind != ItemKind::Message {
            return Vec::new();
        }
        let text = view
            .payload
            .get("text")
            .and_then(|text| text.as_str())
            .unwrap_or_default();
        match view.payload.get("role").and_then(|role| role.as_str()) {
            Some("user") => {
                let mut state = self.state.lock();
                match state.turn_id.clone() {
                    Some(turn_id) => vec![OfficialEvent::turn_item_added(
                        view.seq,
                        &self.logical_id,
                        &turn_id,
                        OfficialMessageItem::user(&view.item_id, &turn_id, text),
                    )],
                    None => {
                        let turn_id = turn_id_for_item(&view.item_id);
                        let created_at = unix_from_rfc3339(&view.created_at);
                        state.turn_id = Some(turn_id);
                        state.turn_created_at = Some(created_at);
                        state.pending_user_item = Some(PendingUserItem {
                            seq: view.seq,
                            item_id: view.item_id.clone(),
                            text: text.to_owned(),
                            created_at,
                        });
                        Vec::new()
                    }
                }
            }
            Some("assistant") if view.payload.get("complete") == Some(&json!(true)) => {
                let facts = {
                    let state = self.state.lock();
                    let Some(turn_id) = state.turn_id.clone() else {
                        return Vec::new();
                    };
                    // Written by `finish_turn`; a row persisted before these
                    // keys existed still replays as the final answer at index 0.
                    let phase = view
                        .payload
                        .get("phase")
                        .and_then(Value::as_str)
                        .unwrap_or("final_answer")
                        .to_owned();
                    let output_index = u32::try_from(
                        view.payload
                            .get("outputIndex")
                            .and_then(Value::as_u64)
                            .unwrap_or(0),
                    )
                    .unwrap_or(u32::MAX);
                    (turn_id, phase, output_index)
                };
                let (turn_id, phase, output_index) = facts;
                let item = OfficialMessageItem::assistant(&view.item_id, &turn_id, text)
                    .with_phase(Some(&phase));
                let mut events = Vec::with_capacity(if emit_added { 5 } else { 3 });
                if emit_added {
                    events.push(OfficialEvent::turn_assistant_item_added(
                        &view.item_id,
                        &self.logical_id,
                        &turn_id,
                        item.clone(),
                    ));
                    events.push(OfficialEvent::turn_content_part_added(
                        &view.item_id,
                        &self.logical_id,
                        &turn_id,
                        output_index,
                        text,
                    ));
                }
                events.push(OfficialEvent::turn_output_text_done(
                    view.seq,
                    &self.logical_id,
                    &turn_id,
                    &view.item_id,
                    output_index,
                    text,
                ));
                events.push(OfficialEvent::turn_content_part_done(
                    view.seq,
                    &self.logical_id,
                    &turn_id,
                    &view.item_id,
                    output_index,
                    text,
                ));
                events.push(OfficialEvent::turn_item_done(
                    view.seq,
                    &self.logical_id,
                    &turn_id,
                    output_index,
                    item,
                ));
                events
            }
            _ => Vec::new(),
        }
    }
}
