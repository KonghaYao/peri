//! Coalesce invalidations and read only the current view. A receipt is applied
//! only if session, attachment epoch and navigation still match.
use super::{Action, BOARD, STATES, Summary, Tab, TaskSort, View};
use crate::acp_client::AcpTuiClient;
use crate::kit::atoms::{ACP_CLIENT_HANDLE, COORDINATOR_ACTIVE};
use parking_lot::Mutex;
use peri_acp_types::board::{Messages, Tasks};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

struct Reader {
    changed: Notify,
    stop: CancellationToken,
}

static READER: Mutex<Option<Arc<Reader>>> = Mutex::new(None);

pub(crate) fn reset() {
    if let Some(old) = READER.lock().take() {
        old.stop.cancel()
    }
    let atom = BOARD.state();
    let mut view = atom.write();
    *view = View {
        generation: view.generation.wrapping_add(1),
        ..Default::default()
    };
}

pub(crate) fn refresh() {
    if !COORDINATOR_ACTIVE.get() {
        return;
    }
    let (Some(client), Ok(runtime)) = (
        ACP_CLIENT_HANDLE.get().cloned(),
        tokio::runtime::Handle::try_current(),
    ) else {
        BOARD.state().write().error = Some("board-offline");
        return;
    };
    let mut reader = READER.lock();
    if !COORDINATOR_ACTIVE.get() {
        return;
    }
    reader
        .get_or_insert_with(|| {
            let next = Arc::new(Reader {
                changed: Notify::new(),
                stop: CancellationToken::new(),
            });
            let this = next.clone();
            runtime.spawn(async move {
                tokio::select! {
                    biased;
                    _=this.stop.cancelled()=>{},
                    _=consume(&client,&this)=>{},
                }
            });
            next
        })
        .changed
        .notify_one();
}

type Result<T> = std::result::Result<T, &'static str>;
type Identity = (String, u64);

async fn request<T: DeserializeOwned>(
    client: &AcpTuiClient,
    identity: &Identity,
    method: &str,
    mut args: Value,
) -> Result<T> {
    args["sessionId"] = json!(identity.0);
    let value = client
        .send_session_request(identity, method, args)
        .await
        .map_err(|e| match e.code {
            -32601 => "board-disabled",
            -32003 => "board-denied",
            -32004 => "board-missing",
            -32005 => "board-stale",
            -32602 => "board-invalid",
            _ => "board-offline",
        })?;
    serde_json::from_value(value).map_err(|_| "board-invalid")
}

#[derive(Default)]
struct Refresh {
    tasks: Tasks,
    thread: Option<Messages>,
    inbox: Option<Messages>,
    selected: Option<String>,
}

fn page(cursor: &str) -> Value {
    let mut params = json!({"limit":32});
    if !cursor.is_empty() {
        params["cursor"] = json!(cursor)
    }
    params
}

async fn fetch(client: &AcpTuiClient, identity: &Identity, view: &View) -> Result<Refresh> {
    let mut params = page(&view.page.cursor);
    params["state"] = json!(STATES[view.filter]);
    let mut tasks: Tasks = request(client, identity, "board/tasks", params).await?;
    // Sort after paging. A sort never changes the server cursor.
    if view.sort == TaskSort::State {
        tasks
            .tasks
            .sort_by_key(|t| super::collapsed_rank(&t.state).unwrap_or(3));
    } else {
        tasks
            .tasks
            .sort_by_key(|t| t.id.parse::<u64>().unwrap_or(u64::MAX));
    }
    let mut selected = view.selected.clone();
    if view.tab == Tab::Tasks && !tasks.tasks.iter().any(|t| Some(&t.id) == selected.as_ref()) {
        selected = tasks.tasks.first().map(|t| t.id.clone());
    }
    let mut update = Refresh {
        tasks,
        selected,
        ..Default::default()
    };
    if !view.expanded {
        return Ok(update);
    }
    let mut params = page(&view.current_page().cursor);
    match view.tab {
        Tab::Tasks => {}
        Tab::Thread => {
            if let Some(id) = &view.selected {
                params["taskId"] = json!(id);
                update.thread = Some(request(client, identity, "board/thread", params).await?);
            }
        }
        Tab::Inbox => update.inbox = Some(request(client, identity, "board/inbox", params).await?),
    }
    Ok(update)
}

fn publish(view: &mut View, old: &View, result: Result<Refresh>) {
    if view.generation != old.generation || view.revision != old.revision {
        return;
    }
    view.loading = false;
    let update = match result {
        Ok(update) => update,
        Err(error) => {
            view.error = Some(error);
            return;
        }
    };
    view.error = None;
    view.summary = Some(Summary::from_page(&update.tasks));
    if !view.expanded {
        return;
    }
    view.page.next = update.tasks.cursor.clone().unwrap_or_default();
    view.tasks = update.tasks;
    if let Some(inbox) = update.inbox {
        view.inbox_page.next = inbox.cursor.clone().unwrap_or_default();
        view.inbox = inbox;
    }
    if let Some(thread) = update.thread {
        view.thread_page.next = thread.cursor.clone().unwrap_or_default();
        view.thread = thread;
    }
    if let Some(id) = update.selected {
        view.choose(id)
    } else if view.tab == Tab::Tasks {
        view.selected = None;
        view.thread = Default::default();
        view.thread_page = Default::default();
        view.detail_page = Default::default();
    }
}

// A filtered cursor can disappear when the preceding task changes state.
// Keep the filter and selection but reload the first page exactly once.
fn recover_missing_page(view: &mut View, old: &View) -> bool {
    if view.generation != old.generation
        || view.revision != old.revision
        || old.current_page().cursor.is_empty()
    {
        return false;
    }
    *view.current_page_mut() = Default::default();
    view.loading = true;
    view.revision = view.revision.wrapping_add(1);
    true
}

async fn consume(client: &AcpTuiClient, reader: &Reader) {
    loop {
        // Slow reconciliation recovers a dropped final notification. Normal updates
        // use the session-scoped invalidation stream rather than full snapshots.
        tokio::select! {
            _=reader.changed.notified()=>{},
            _=peri_time::sleep(Duration::from_secs(60))=>{},
        }
        peri_time::sleep(Duration::from_millis(60)).await;
        let Some(identity) = client.stable_session_identity() else {
            peri_time::sleep(Duration::from_millis(350)).await;
            reader.changed.notify_one();
            continue;
        };
        let old = BOARD.state().read().clone();
        let result = fetch(client, &identity, &old).await;
        if client.stable_session_identity().as_ref() == Some(&identity)
            && !reader.stop.is_cancelled()
        {
            let state = BOARD.state();
            let mut view = state.write();
            let stale = matches!(result, Err("board-stale"));
            publish(&mut view, &old, result);
            if stale && recover_missing_page(&mut view, &old) {
                reader.changed.notify_one();
            }
        }
    }
}

pub(super) fn dispatch(action: Action) {
    if !matches!(action, Action::Write(..)) {
        let dirty = BOARD.state().write().change(action);
        if dirty {
            refresh()
        }
        return;
    }
    let (Some(client), Ok(runtime)) = (
        ACP_CLIENT_HANDLE.get().cloned(),
        tokio::runtime::Handle::try_current(),
    ) else {
        BOARD.state().write().write_error = Some("board-offline");
        return;
    };
    let Some(identity) = client.stable_session_identity() else {
        BOARD.state().write().write_error = Some("board-offline");
        return;
    };
    let (method, args, generation) = {
        let state = BOARD.state();
        let mut view = state.write();
        if view.saving || !view.expanded || view.loading || !COORDINATOR_ACTIVE.get() {
            return;
        }
        let Action::Write(method, id) = action else {
            return;
        };
        if view.selected.as_ref() != Some(&id) {
            return;
        }
        let args = json!({"taskId":id});
        view.saving = true;
        view.write_error = None;
        (method, args, view.generation)
    };
    runtime.spawn(async move {
        let result = request::<Value>(&client, &identity, method, args).await;
        if client.stable_session_identity().as_ref() != Some(&identity) {
            return;
        }
        {
            let state = BOARD.state();
            let mut view = state.write();
            if view.generation != generation {
                return;
            }
            view.saving = false;
            if let Err(error) = result {
                view.write_error = Some(error);
                return;
            }
            view.more = false;
            view.detail_page = Default::default();
            view.revision = view.revision.wrapping_add(1);
        }
        refresh();
    });
}

#[cfg(test)]
#[path = "data_test.rs"]
mod tests;
