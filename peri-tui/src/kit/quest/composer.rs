//! A reply changes the destination of the existing composer. Only InputArea
//! owns the editor and its parked drafts, never the transcript.
use super::{Quote, atoms};
use ratatui_kit::prelude::Atom;
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReplyTarget {
    pub(crate) session: String,
    pub(crate) epoch: u64,
    pub(crate) quote: Quote,
}

pub(crate) static REPLY: Atom<Option<ReplyTarget>> = Atom::new(|| None);
pub(crate) static REPLY_SENT: Atom<(u64, String)> = Atom::new(|| (0, String::new()));
pub(crate) static DRAFTS: Atom<HashSet<String>> = Atom::new(HashSet::new);
// A click changes the requested target synchronously. The composer exchanges
// drafts in its next effect. Never submit an editor under a different target.
pub(crate) static SWITCHING: Atom<bool> = Atom::new(|| false);
pub(crate) static PASTING: Atom<bool> = Atom::new(|| false);

pub(crate) fn reply_switching() -> bool {
    SWITCHING.get() || PASTING.get()
}

pub(crate) fn select_reply(session: &str, epoch: u64, quote: Quote) {
    if epoch != atoms::BRIDGE_RESET_COUNTER.get()
        || session != *atoms::ACTIVE_SESSION_ID.state().read()
        || REPLY
            .state()
            .read()
            .as_ref()
            .is_some_and(|r| r.session == session && r.epoch == epoch && r.quote.id == quote.id)
    {
        return;
    }
    SWITCHING.set(true);
    REPLY.set(Some(ReplyTarget {
        session: session.to_owned(),
        epoch,
        quote,
    }));
}

pub(crate) fn cancel_reply() {
    if REPLY.state().read().is_some() {
        SWITCHING.set(true);
        REPLY.set(None);
    }
}

pub(crate) fn reply_sent(id: &str) {
    if REPLY
        .state()
        .read()
        .as_ref()
        .is_some_and(|r| r.quote.id == id)
    {
        cancel_reply();
        let sent = REPLY_SENT.state();
        let mut last = sent.write();
        *last = (last.0.wrapping_add(1), id.to_owned());
    }
}

pub(crate) fn reset() {
    if super::enabled() {
        cancel_reply();
        DRAFTS.set(HashSet::new());
        REPLY_SENT.set((0, String::new()));
    }
}
