//! Execution target projection only. The Host owns the idle gate and the
//! workspace epoch. No session transition, history reset or prompt is sent.
use std::sync::Arc;
use std::time::Duration;

use peri_acp::transport::types::AcpError;
use ratatui_kit::prelude::*;
use uuid::Uuid;

use crate::acp_client::client::execution_targets::{Target, Targets};
use crate::i18n;
use crate::kit::{atoms, popup_overlay, steer_state};

type Identity = (String, u64);

#[derive(Clone, Debug, Default)]
pub(crate) struct ViewState {
    pub identity: Option<Identity>,
    pub page: Option<Arc<Targets>>,
    pub error: Option<String>,
    pub pending: Option<Uuid>,
    pub switching: bool,
    pub uncertain: bool,
    unsupported: bool,
}

pub(crate) static VIEW: Atom<ViewState> = Atom::new(ViewState::default);
pub(crate) static SUSPENDED: Atom<bool> = Atom::new(|| false);
static TURN: Atom<u64> = Atom::new(|| 0);

pub(crate) fn reset() {
    VIEW.set(ViewState::default());
    SUSPENDED.set(false);
    if *atoms::POPUP_KIND.state().read() == Some(atoms::PopupKind::WorkspaceSwitch) {
        popup_overlay::close_popup();
    }
}

/// The bridge treats await_wake as idle for its spinner. It is not idle for HMR.
pub(crate) fn turn_started() {
    SUSPENDED.set(false);
    let view = VIEW.state();
    let mut value = view.write();
    if !value.switching {
        // A targets query from before this turn cannot revive its proposal.
        value.pending = None;
        if let Some(page) = &mut value.page {
            Arc::make_mut(page).proposal = None;
        }
    }
}

pub(crate) fn turn_finished() {
    SUSPENDED.set(false);
    TURN.set(TURN.get().wrapping_add(1));
}

/// Subscribe once after a stable session opens, then read proposals after turn
/// completion. Do not issue network requests in a component's render body.
pub(crate) fn mount(hooks: &mut Hooks<'_, '_>) {
    let session = hooks.use_atom(&atoms::ACTIVE_SESSION_ID).read().clone();
    let reset = *hooks.use_atom(&atoms::BRIDGE_RESET_COUNTER).read();
    let cwd = hooks.use_atom(&atoms::ACTIVE_EXECUTION_CWD).read().clone();
    let preparing = *hooks.use_atom(&atoms::SESSION_PREPARING).read();
    let turn = *hooks.use_atom(&TURN).read();
    let ready = !session.is_empty() && cwd.is_some() && !preparing;
    hooks.use_effect(
        move || {
            if ready && !VIEW.state().read().unsupported {
                refresh();
            }
        },
        (session, reset, cwd, preparing, turn),
    );
}

fn current_identity() -> Option<Identity> {
    let identity = atoms::ACP_CLIENT_HANDLE.get()?.stable_session_identity()?;
    (identity.0 == *atoms::ACTIVE_SESSION_ID.state().read()).then_some(identity)
}

pub(crate) fn input_blocked() -> bool {
    let view = VIEW.state();
    let state = view.read();
    state.switching || state.uncertain
}

pub(crate) fn notify(message: String) {
    atoms::NOTIFICATION.set(Some(atoms::Notification {
        message,
        until: peri_time::monotonic_now() + Duration::from_secs(4),
    }));
}

pub(crate) fn busy() -> bool {
    if atoms::ACP_STATE.state().read().is_loading
        || SUSPENDED.get()
        || atoms::SESSION_PREPARING.get()
        || atoms::SESSION_RESTORING.get()
        || atoms::BG_DISPLAY
            .state()
            .read()
            .iter()
            .any(|task| task.is_active)
        || !atoms::INPUT_BUFFER.state().read().is_empty()
        || atoms::HITL_PENDING.state().read().is_some()
        || atoms::ASK_USER_PENDING.state().read().is_some()
    {
        return true;
    }
    let session = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let queue = steer_state::STEERS.state();
    let queue = queue.read();
    queue.direct_submitting(&session, atoms::BRIDGE_RESET_COUNTER.get())
        || !queue.rows(&session).is_empty()
}

pub(crate) fn has_draft_mentions() -> bool {
    peri_acp::host::has_workspace_mentions(&atoms::INPUT_SNAPSHOT.state().read().text)
}

pub(crate) fn open() {
    if current_identity().is_none() {
        notify(i18n::tr("workspace-not-ready"));
        return;
    }
    popup_overlay::open_popup(atoms::PopupKind::WorkspaceSwitch);
    refresh();
}

pub(crate) fn refresh() {
    let Some(client) = atoms::ACP_CLIENT_HANDLE.get().cloned() else {
        return;
    };
    let Some(identity) = current_identity() else {
        return;
    };
    let token = Uuid::new_v4();
    {
        let view = VIEW.state();
        let mut state = view.write();
        if state.pending.is_some() || state.switching {
            return;
        }
        if state.identity.as_ref() != Some(&identity) {
            *state = ViewState {
                identity: Some(identity.clone()),
                ..ViewState::default()
            };
        }
        state.pending = Some(token);
        state.error = None;
    }
    let language = i18n::current_language();
    tokio::spawn(async move {
        let result = client.execution_targets(&identity).await;
        if client.stable_session_identity().as_ref() == Some(&identity) {
            let _ = i18n::with_language(&language, || publish(&identity, token, result));
        }
    });
}

pub(crate) fn submit(seen: &ViewState, selected: usize) {
    let Some(client) = atoms::ACP_CLIENT_HANDLE.get().cloned() else {
        return;
    };
    let Some(identity) = current_identity() else {
        return;
    };
    if busy() || client.session_admission_snapshot().pending_load {
        notify(i18n::tr("workspace-busy"));
        return;
    }
    if has_draft_mentions() {
        notify(i18n::tr("workspace-draft-mentions"));
        return;
    }
    let Some(page) = seen.page.clone() else {
        return;
    };
    let Some(target) = page.targets.get(selected) else {
        return;
    };
    if !page.enabled || target.target_id == page.active_target {
        return;
    }
    let token = Uuid::new_v4();
    {
        let view = VIEW.state();
        let mut state = view.write();
        if !state.can_confirm(&identity, &page) {
            notify(i18n::tr("workspace-stale"));
            return;
        }
        state.pending = Some(token);
        state.switching = true;
        state.error = None;
    }
    let target_id = target.target_id.clone();
    let language = i18n::current_language();
    tokio::spawn(async move {
        let request_id = page
            .proposal
            .as_ref()
            .filter(|p| p.target_id == target_id)
            .map(|p| p.request_id.as_str());
        let result = client
            .switch_workspace(
                &identity,
                page.workspace_epoch,
                &target_id,
                token,
                request_id,
            )
            .await;
        if client.stable_session_identity().as_ref() != Some(&identity) {
            return;
        }
        let _ = i18n::with_language(&language, || publish(&identity, token, result));
    });
}

impl ViewState {
    fn can_confirm(&self, identity: &Identity, seen: &Arc<Targets>) -> bool {
        self.identity.as_ref() == Some(identity)
            && self.pending.is_none()
            && self.error.is_none()
            && !self.switching
            && !self.uncertain
            && self
                .page
                .as_ref()
                .is_some_and(|page| Arc::ptr_eq(page, seen))
    }

    pub fn show_picker(&self) -> bool {
        !self.unsupported && self.identity.is_some()
    }

    pub fn status_label(&self) -> Option<String> {
        if self.uncertain {
            return Some(i18n::tr("workspace-unknown"));
        }
        let page = self.page.as_deref()?;
        let target = page.active()?;
        if !page.enabled && page.is_local() {
            return None;
        }
        let mut label = format!("{} · {}", endpoint(target), page.cwd);
        if self.switching {
            label.push_str(" · …");
        } else if let Some(proposal) = &page.proposal {
            label.push_str(&format!(" → {}", proposal.target_id));
        }
        Some(label)
    }

    fn local_epoch(&self) -> Option<u64> {
        if self.uncertain || self.switching {
            return None;
        }
        match &self.page {
            Some(page) if page.is_local() => Some(page.workspace_epoch),
            None if self.unsupported => Some(0),
            // Until the first target query returns, an already-open session
            // may be restoring a remote default. Never infer it from local cwd.
            None if self.identity.is_none()
                && (atoms::ACP_CLIENT_HANDLE.get().is_none()
                    || atoms::ACTIVE_SESSION_ID.state().read().is_empty()) =>
            {
                Some(0)
            }
            _ => None,
        }
    }
}

pub(crate) fn endpoint(row: &Target) -> String {
    match row.transport.as_str() {
        "local" => i18n::tr("workspace-local"),
        "ssh" => format!("SSH · {}", row.host.as_deref().unwrap_or(&row.target_id)),
        other => format!("{} · {}", other.to_uppercase(), row.target_id),
    }
}

// Snapshot commits hold this read guard through FILE_LIST publication. A scan
// which finished late cannot put A's list back after A → B → A.
pub(crate) fn with_local_epoch<T>(apply: impl FnOnce(Option<u64>) -> T) -> T {
    let view = VIEW.state();
    let state = view.read();
    apply(state.local_epoch())
}

fn publish(identity: &Identity, token: Uuid, result: Result<Targets, AcpError>) {
    let view = VIEW.state();
    let mut state = view.write();
    if state.identity.as_ref() != Some(identity) || state.pending != Some(token) {
        return;
    }
    state.pending = None;
    let switching = std::mem::take(&mut state.switching);
    match result {
        Ok(page) => {
            let previous = state.page.as_deref();
            if previous.is_some_and(|old| {
                page.workspace_epoch < old.workspace_epoch
                    || (page.workspace_epoch == old.workspace_epoch
                        && (page.active_target != old.active_target || page.cwd != old.cwd))
            }) {
                state.uncertain = true;
                state.error = Some(i18n::tr("workspace-unknown"));
                return;
            }
            let changed = previous.is_some_and(|old| page.workspace_epoch != old.workspace_epoch);
            let proposal = page.proposal.is_some()
                && previous.and_then(|old| old.proposal.as_ref()) != page.proposal.as_ref();
            if changed {
                invalidate_file_context();
            } else if !page.is_local() {
                atoms::FILE_LIST.state().write().clear();
            }
            let recovered = changed && state.uncertain;
            state.unsupported = !page.enabled;
            state.page = Some(Arc::new(page));
            state.error = None;
            state.uncertain = false;
            if changed && (switching || recovered) {
                if *atoms::POPUP_KIND.state().read() == Some(atoms::PopupKind::WorkspaceSwitch) {
                    popup_overlay::close_popup();
                }
                notify(format!(
                    "{}  {}",
                    i18n::tr("workspace-switched"),
                    state.status_label().unwrap_or_default()
                ));
            } else if proposal {
                notify(i18n::tr("workspace-proposed"));
            }
        }
        Err(err) => {
            tracing::warn!(%err, switching, "workspace request failed");
            if err.code == -32601 && state.page.is_none() {
                state.unsupported = true;
                state.error = Some(i18n::tr("workspace-disabled"));
                return;
            }
            // A transport failure leaves open the possibility that B committed.
            // Only a read of the authoritative state may lift this input fence.
            if switching && err.code == -32603 && !err.message.contains("workspace_busy") {
                state.uncertain = true;
            }
            let message = if err.message.contains("workspace_busy") {
                i18n::tr("workspace-busy")
            } else {
                format!("{}  {}", i18n::tr("workspace-failed"), err.message)
            };
            state.error = Some(message.clone());
            if switching {
                notify(message);
            }
        }
    }
}

/// Keep active_session_id, the local owner cwd, input text and conversation.
/// Only references to material belonging to the previous execution are retired.
fn invalidate_file_context() {
    atoms::FILE_LIST.state().write().clear();
    atoms::AT_MENTION_ACTIVE.set(false);
    atoms::MENTION_PREFIX.state().write().clear();
    atoms::MENTION_SELECTED_INDEX.set(0);
    atoms::PENDING_ATTACHMENTS.state().write().clear();
    atoms::PENDING_PLUGIN_SELECTIONS.state().write().clear();
    atoms::PREDICTION.set(atoms::PredictionState::default());
    atoms::REWIND_QUERY_GEN.set(atoms::REWIND_QUERY_GEN.get().wrapping_add(1));
    atoms::REWIND_PREVIEW.set(None);
    atoms::REWIND_TARGET_TEXT.set(None);
    atoms::REWIND_PREVIEW_FINGERPRINT.set(None);
    atoms::REWIND_BUDGET_STATE.set(atoms::RewindBudgetState::Idle);
    atoms::REWIND_QUERY_ERROR.set(None);
    atoms::IMAGE_HOVER.set(None);
    atoms::IMAGE_PREVIEW_HOVER.set(None);
    crate::kit::image_overlay::request_preview(None);
}

#[cfg(test)]
#[path = "workspace_switch_test.rs"]
mod tests;
