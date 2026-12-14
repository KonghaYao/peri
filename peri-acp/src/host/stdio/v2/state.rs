//! Connection and per-session state for the ACP v2 stdio protocol.
//!
//! One connection holds a slot per attached session. Each slot owns the
//! foreground state machine, its turn epoch, the blocking-request count that
//! aggregates permissions/elicitations, its prompt receipts and (from S4) replay.
//! All decisions are made while holding the connection mutex so the published
//! order matches the decision order.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::transport::types::{AcpError, RequestId};

use super::capabilities::ClientCapabilities;
use super::prompts::Prompts;
use super::replay::Deferred;

/// Upper bound on notifications parked while a setup request is in flight. The
/// hold exists to avoid losing a handful of metadata updates, not to buffer a
/// stream: past the bound the adapter drops and keeps serving.
pub(super) const MAX_HELD_UPDATES: usize = 256;

/// Aggregate foreground activity of one session (pinned `StateUpdate`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Foreground {
    #[default]
    Idle,
    Running,
    RequiresAction,
}

impl Foreground {
    pub(super) fn is_idle(self) -> bool {
        matches!(self, Self::Idle)
    }
}

/// Whether the client can already address this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Attach {
    /// Setup completed: notifications flow straight through.
    Attached,
    /// A setup request is in flight: metadata updates are parked until then.
    Attaching,
}

/// Replay state of one session. Presence means replay is streaming.
#[derive(Default)]
pub(super) struct Replay {
    /// Chunk identities already streamed, so a replayed message restarts with a
    /// replacement boundary instead of appending twice.
    pub messages: HashSet<(String, String)>,
}

pub(super) struct Slot {
    pub attach: Attach,
    /// Whether a setup on this slot ever completed. Only a completed attach may
    /// restore `Attached` after a failed takeover; while every setup is still
    /// pending the slot stays `Attaching`.
    pub attached: bool,
    /// Identity of this slot object within the connection. A slot dropped by
    /// close/delete and re-created by a later attach gets a new value, so a
    /// completion captured before the close cannot act on its replacement.
    pub incarnation: u64,
    /// Identity of the newest setup that bound this slot. A failed setup only
    /// undoes the slot when it still owns it.
    pub setup: u64,
    /// The newest setup that completed an attach, owning or stale. A failed
    /// takeover cannot hand the slot back to a pending attempt older than this
    /// one: an attach already superseded it.
    pub attached_setup: u64,
    /// Turn identity. Bumped on start, end, cancel and teardown so a stale
    /// blocking-request completion cannot publish a state for a newer turn.
    pub epoch: u64,
    pub foreground: Foreground,
    /// Unfinished blocking peer requests (permission/elicitation) of this turn.
    pub blocking: usize,
    pub execution_failed: bool,
    pub prompts: Prompts,
    /// Replay state of each setup attempt that asked for a cursor replay,
    /// keyed by its setup id. Keeping it per attempt lets a failed takeover
    /// hand the replay (and each message's replacement boundary) back intact.
    pub replays: HashMap<u64, Replay>,
    /// The setup attempt whose replay currently streams, if any. A cursorless
    /// attempt stops the stream but leaves earlier attempts' state in `replays`.
    pub replay_owner: Option<u64>,
    /// The newest `state_update` suppressed while live updates were held for a
    /// replay. A successful replay reports it through its authoritative
    /// snapshot; a failed one publishes it, so the client still learns that the
    /// turn ended and why.
    pub pending_state: Option<Value>,
    /// Live updates parked while this slot replays and until the owning resume
    /// reply flushes them. Presence and bounds are owned by [`Deferred`].
    pub deferred: Deferred,
    /// The session's configuration options as last reported by the host, in
    /// their v2 shape. `session/set_config_option` validates against this list so
    /// an unknown id or an out-of-range value is refused instead of being
    /// silently accepted.
    pub config: Vec<Value>,
    held: Vec<Value>,
}

impl Slot {
    pub(super) fn new(attach: Attach) -> Self {
        Self {
            attach,
            attached: false,
            incarnation: 0,
            setup: 0,
            attached_setup: 0,
            epoch: 0,
            foreground: Foreground::Idle,
            blocking: 0,
            execution_failed: false,
            prompts: Prompts::default(),
            replays: HashMap::new(),
            replay_owner: None,
            pending_state: None,
            deferred: Deferred::default(),
            config: Vec::new(),
            held: Vec::new(),
        }
    }

    /// Bind this setup attempt's replay mode.
    ///
    /// A cursor replay starts a fresh stream owned by the attempt. A cursorless
    /// attempt stops the active stream without discarding earlier attempts'
    /// chunk identities, so a handback can resume exactly where it was.
    pub(super) fn start_setup_replay(&mut self, owner: u64, replay: bool) {
        self.replays.remove(&owner);
        if replay {
            self.replays.insert(owner, Replay::default());
            self.replay_owner = Some(owner);
            self.deferred.begin();
        } else {
            self.replay_owner = None;
        }
    }

    /// Drop one attempt's replay state; returns whether it was streaming.
    pub(super) fn end_setup_replay(&mut self, owner: u64) -> bool {
        self.replays.remove(&owner);
        if self.replay_owner == Some(owner) {
            self.replay_owner = None;
            true
        } else {
            false
        }
    }

    /// Whether a replay stream is active on this slot.
    pub(super) fn is_replaying(&self) -> bool {
        self.replay_owner
            .is_some_and(|owner| self.replays.contains_key(&owner))
    }

    /// The active attempt's replay state.
    pub(super) fn active_replay_mut(&mut self) -> Option<&mut Replay> {
        let owner = self.replay_owner?;
        self.replays.get_mut(&owner)
    }

    /// Replay coalesces snapshots. Keep the whole matching envelope so the
    /// caller can still pair its run identity and inspect any execution error.
    pub(super) fn take_suppressed_state(&mut self) -> Option<Value> {
        let params = self.pending_state.take()?;
        let expected = match self.foreground {
            Foreground::Idle => "idle",
            Foreground::Running => "running",
            Foreground::RequiresAction => "requires_action",
        };
        (params["update"]["state"] == expected).then_some(params)
    }

    /// Foreground work started. Returns whether `running` must be published.
    pub(super) fn begin_turn(&mut self) -> bool {
        if !self.foreground.is_idle() {
            return false;
        }
        self.epoch += 1;
        self.blocking = 0;
        self.execution_failed = false;
        self.foreground = Foreground::Running;
        true
    }

    /// A blocking peer request is about to be sent.
    ///
    /// Returns the epoch its completion must match and whether
    /// `requires_action` must be published. Idle sessions are not blocked on
    /// user action: only foreground work warrants the state.
    pub(super) fn block(&mut self) -> Option<(u64, bool)> {
        match self.foreground {
            Foreground::Idle => None,
            Foreground::Running => {
                self.blocking = 1;
                self.foreground = Foreground::RequiresAction;
                Some((self.epoch, true))
            }
            // Another permission/elicitation of the same turn: the session is
            // already `requires_action` and stays there until the last one ends.
            Foreground::RequiresAction => {
                self.blocking += 1;
                Some((self.epoch, false))
            }
        }
    }

    /// A blocking peer request completed (any outcome). Returns whether
    /// `running` must be published because this was the last one outstanding.
    ///
    /// The completion names both the slot incarnation and the turn epoch it was
    /// captured under; either changing means the request belonged to a slot or
    /// turn this session no longer has.
    pub(super) fn unblock(&mut self, incarnation: u64, epoch: u64) -> bool {
        if self.incarnation != incarnation
            || self.epoch != epoch
            || self.foreground != Foreground::RequiresAction
        {
            return false;
        }
        self.blocking = self.blocking.saturating_sub(1);
        if self.blocking > 0 {
            return false;
        }
        self.foreground = Foreground::Running;
        true
    }

    /// The foreground turn ended. Returns whether `idle` must be published.
    pub(super) fn end_turn(&mut self) -> bool {
        let published = !self.foreground.is_idle();
        self.foreground = Foreground::Idle;
        self.blocking = 0;
        self.epoch += 1;
        published
    }

    /// The whole turn is being cancelled: stale completions must not publish.
    pub(super) fn cancel_turn(&mut self) {
        self.epoch += 1;
        self.blocking = 0;
    }

    pub(super) fn hold(&mut self, update: Value) {
        if self.held.len() < MAX_HELD_UPDATES {
            self.held.push(update);
        } else {
            tracing::warn!(
                held = self.held.len(),
                "ACP v2 attach hold is full; dropping a parked session update"
            );
        }
    }

    pub(super) fn flush_held(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.held)
    }
}

/// Outcome of routing one inbound v2 request.
pub(super) enum Routed {
    /// Forward to the shared host under its own method name or an internal request.
    ///
    /// `id` is the request id the host must answer with: the client's own id for
    /// passthrough methods, a fresh internal id where the adapter keeps the
    /// client request open (prompt admission).
    Forward {
        id: RequestId,
        method: String,
        params: Value,
    },
    /// The adapter answered on its own (rejection or a protocol-level no-op).
    Answered(Result<Value, AcpError>),
    /// The request is parked inside the adapter (idempotent prompt waiter).
    Parked,
}

/// A request this adapter answered on the host's behalf.
pub(super) enum Reply {
    /// The client declarations become connection state only once the host
    /// confirms the initialization.
    Initialize(ClientCapabilities),
    Setup {
        /// `Some` for resume (the id is known up front), `None` for new.
        session: Option<String>,
        replay: bool,
        /// The setup that bound the slot. A failure only unwinds this attempt.
        owner: u64,
    },
    Close(String),
    Delete(String),
    Input(String),
    Withdraw(String),
    Cancel,
    /// A successful option change refreshes this slot's option cache.
    ConfigOptions(String),
    /// `session/list`: the private internal query; the client's reply is
    /// written once the host has paged storage.
    SessionList {
        client: RequestId,
    },
}

#[derive(Default)]
pub(super) struct Connection {
    /// A non-initialize request has arrived. Repeating `initialize` is only
    /// allowed before this point.
    pub started: bool,
    /// Set only after the host confirms a successful v2 handshake.
    pub client: Option<ClientCapabilities>,
    pub replies: HashMap<RequestId, Reply>,
    pub slots: HashMap<String, Slot>,
    /// Source of [`Slot::incarnation`]. Monotonic per connection.
    next_incarnation: u64,
}

impl Connection {
    pub(super) fn extensions(&self) -> bool {
        self.client.is_some_and(|client| client.extensions)
    }

    /// Insert a slot if absent; a new slot gets a fresh connection-wide identity.
    pub(super) fn insert_slot(&mut self, session_id: &str, attach: Attach) -> &mut Slot {
        use std::collections::hash_map::Entry;

        match self.slots.entry(session_id.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                self.next_incarnation = self.next_incarnation.wrapping_add(1);
                let incarnation = self.next_incarnation;
                let mut slot = Slot::new(attach);
                slot.incarnation = incarnation;
                entry.insert(slot)
            }
        }
    }

    /// The newest setup still in flight for one session, if any.
    ///
    /// A failed setup hands the slot back to this attempt, so its completion
    /// performs the flush and the `replay_complete` the failed one no longer
    /// can. The current reply is removed from `replies` before its result is
    /// applied, so only older attempts for the same session are returned.
    pub(super) fn newest_pending_setup(&self, session_id: &str) -> Option<(u64, bool)> {
        self.replies
            .values()
            .filter_map(|reply| match reply {
                Reply::Setup {
                    session: Some(session),
                    owner,
                    replay,
                    ..
                } if session == session_id => Some((*owner, *replay)),
                _ => None,
            })
            .max_by_key(|(owner, _)| *owner)
    }

    /// The slot of a session this connection may still address.
    pub(super) fn slot(&self, session_id: &str) -> Option<&Slot> {
        self.slots
            .get(session_id)
            .filter(|slot| slot.attach == Attach::Attached)
    }

    /// The session whose in-flight prompt owns this JSON-RPC request id.
    pub(super) fn prompt_target(&self, id: &RequestId) -> Option<(String, String)> {
        self.slots.iter().find_map(|(session_id, slot)| {
            slot.prompts
                .target(id)
                .map(|(_, input_id)| (session_id.clone(), input_id))
        })
    }

    /// Reject every parked prompt waiter of one receipt id, in any slot.
    pub(super) fn reject_prompt(&mut self, input_id: &str) -> Vec<RequestId> {
        self.slots
            .values_mut()
            .flat_map(|slot| slot.prompts.reject(input_id))
            .collect()
    }

    /// Acknowledge every parked prompt waiter of an already-inserted message.
    pub(super) fn acknowledge_prompt(&mut self, input_id: &str) -> Vec<RequestId> {
        self.slots
            .values_mut()
            .flat_map(|slot| slot.prompts.acknowledge(input_id))
            .collect()
    }
}

#[cfg(test)]
#[path = "state_test.rs"]
mod tests;
