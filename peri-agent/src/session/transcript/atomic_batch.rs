//! A settled tool exchange is one owned, FIFO writer transaction, published after ACK.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::anyhow;
use parking_lot::RwLock;

use crate::messages::BaseMessage;
use crate::session::transcript::MessageTranscript;
use crate::session::transcript::PersistOp;
use crate::session::transcript::TranscriptEntry;
use peri_acp_types::store::history;
use peri_acp_types::store::PersistedPayload;

/// Owned transaction passed only by the transcript's checked admission path.
#[derive(Debug)]
pub struct AtomicBatchCommit {
    pub(super) payloads: Vec<PersistedPayload>,
    pub(super) ack: tokio::sync::oneshot::Sender<anyhow::Result<Vec<PersistedPayload>>>,
}

impl MessageTranscript {
    /// Commit a complete exchange without copying it into the bounded append backlog.
    pub(crate) async fn commit_tool_exchange(
        transcript: &Arc<RwLock<Self>>,
        messages: Vec<BaseMessage>,
    ) -> anyhow::Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        let payloads: Vec<_> = messages
            .into_iter()
            .map(PersistedPayload::Message)
            .collect();
        let (writer, prefix, start_len, state, previous) = {
            let mut current = transcript.write();
            if let Some(error) = current.persistence_failure() {
                return Err(anyhow!("transcript persistence failed: {error}"));
            }
            history::ensure_distinct_ids(&payloads, |id| current.id_index.contains_key(&id))?;
            if current.staged.is_some() {
                return Err(anyhow!("cannot commit an exchange over staged messages"));
            }
            let Some(writer) = current.persist_tx_handle() else {
                for payload in payloads {
                    current.push_loaded_payload(payload);
                }
                return Ok(());
            };
            let state = current.compaction_commit_state.clone();
            let previous = state.0.load(Ordering::SeqCst);
            if previous == 1
                || state
                    .0
                    .compare_exchange(previous, 1, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
            {
                return Err(anyhow!(
                    "a transcript commit is already pending; reload the session"
                ));
            }
            let prefix = current.compact_prefix();
            let start_len = current.entries.len();
            (writer, prefix, start_len, state, previous)
        };

        // The same writer drains earlier appends before the indivisible transaction.
        // Pending survives a dropped caller, including the ACK-to-publication window;
        // the owned writer still finishes, and the executor must cold-reload that view.
        let (ack, receive) = tokio::sync::oneshot::channel();
        writer
            .send(PersistOp::CommitBatch(AtomicBatchCommit { payloads, ack }))
            .map_err(|_| anyhow!("transcript persistence writer closed before exchange commit"))?;
        let payloads = receive.await.map_err(|_| {
            anyhow!("transcript persistence writer closed during exchange commit")
        })??;
        let mut current = transcript.write();
        // 只校验影响逻辑前缀的破坏性变更；并发尾部追加按持久化顺序在交换之后保留。
        if current.compact_prefix() != prefix || current.staged.is_some() {
            return Err(anyhow!(
                "transcript changed during exchange commit; reload the session"
            ));
        }
        if payloads
            .iter()
            .any(|payload| current.id_index.contains_key(&payload.id()))
        {
            return Err(anyhow!(
                "transcript changed during exchange commit; reload the session"
            ));
        }
        if start_len >= current.entries.len() {
            for payload in payloads {
                current.push_loaded_payload(payload);
            }
        } else {
            let inserted: Vec<TranscriptEntry> = payloads
                .into_iter()
                .map(|payload| match payload {
                    PersistedPayload::Message(message) => TranscriptEntry::Message(message),
                    PersistedPayload::SystemReminder { id, reminder } => {
                        TranscriptEntry::Reminder { id, reminder }
                    }
                })
                .collect();
            current.entries.splice(start_len..start_len, inserted);
            let tail_ids: Vec<_> = current.entries[start_len..]
                .iter()
                .map(TranscriptEntry::id)
                .collect();
            for (offset, id) in tail_ids.into_iter().enumerate() {
                current.id_index.insert(id, start_len + offset);
            }
            current.bump_append_revision();
        }
        state.restore(previous);
        Ok(())
    }
}

#[cfg(test)]
#[path = "atomic_batch_test.rs"]
mod tests;
