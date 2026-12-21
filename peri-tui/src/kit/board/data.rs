//! Coalesce invalidations and read only the current view. A receipt is applied
//! only if session, attachment epoch and navigation still match.
use super::{Action, BOARD, STATES, Summary, Tab, TaskSort, View};
use crate::acp_client::AcpTuiClient;
use crate::kit::atoms::{ACP_CLIENT_HANDLE, COORDINATOR_ACTIVE};
use parking_lot::Mutex;
use peri_acp_types::board::{Activity, Messages, Tasks};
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
            -32006 => "board-upgrade",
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
    inbox_error: Option<&'static str>,
    history: Option<Messages>,
    activity: Option<Activity>,
    tab_error: Option<&'static str>,
    selected: Option<String>,
}

fn page(cursor: &str) -> Value {
    let mut params = json!({"limit":32});
    if !cursor.is_empty() {
        params["cursor"] = json!(cursor)
    }
    params
}

// vb's open filter excludes failed tasks. Keep those alerts visible when
// expanding the default list, even if no unfinished work remains. Never
// change a cursor, a subsequent page or an explicit status filter.
fn include_failures(tasks: &mut Tasks, view: &View) {
    if view.filter != 0 || !view.page.cursor.is_empty() {
        return;
    }
    let Some(summary) = &tasks.overview else {
        return;
    };
    for task in summary.attention.iter().take(super::SUMMARY_TASK_LIMIT) {
        if task.state == "failed" && !tasks.tasks.iter().any(|row| row.id == task.id) {
            tasks.tasks.push(task.clone());
        }
    }
}

async fn fetch(client: &AcpTuiClient, identity: &Identity, view: &View) -> Result<Refresh> {
    // Do not reuse an inactive task cursor for another tab. When folded
    // only refresh the overview and the inbox badge.
    let task_page = view.expanded && view.tab == Tab::Tasks;
    let mut params = page(if task_page { &view.page.cursor } else { "" });
    params["state"] = json!(STATES[view.filter]);
    if !task_page && view.summary.as_ref().is_some_and(|summary| summary.global) {
        // The overview is independent of the page. Avoid transferring and
        // resolving workers for 32 invisible task bodies on each live tick.
        params["limit"] = json!(1);
    }
    let inbox_params = if view.expanded && view.tab == Tab::Inbox {
        page(&view.inbox_page.cursor)
    } else {
        json!({"limit":1})
    };
    let (tasks, inbox) = tokio::join!(
        request::<Tasks>(client, identity, "board/tasks", params),
        request::<Messages>(client, identity, "board/inbox", inbox_params),
    );
    let mut tasks = tasks?;
    if task_page {
        include_failures(&mut tasks, view);
    }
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
    if task_page
        && !tasks
            .tasks
            .iter()
            .chain(tasks.overview.iter().flat_map(|o| &o.attention))
            .any(|t| Some(&t.id) == selected.as_ref())
    {
        selected = tasks.tasks.first().map(|t| t.id.clone());
    }
    let mut update = Refresh {
        tasks,
        selected,
        ..Default::default()
    };
    match inbox {
        Ok(inbox) => update.inbox = Some(inbox),
        Err(error) => update.inbox_error = Some(error),
    }
    if !view.expanded {
        return Ok(update);
    }
    let mut params = page(&view.current_page().cursor);
    match view.tab {
        Tab::Tasks => {}
        Tab::Thread | Tab::History => {
            if let Some(id) = &view.selected {
                params["taskId"] = json!(id);
                let history = view.tab == Tab::History;
                let method = if history {
                    "board/history"
                } else {
                    "board/thread"
                };
                match request(client, identity, method, params).await {
                    Ok(messages) if history => update.history = Some(messages),
                    Ok(messages) => update.thread = Some(messages),
                    Err(error) => update.tab_error = Some(error),
                }
            }
        }
        Tab::Activity => match request(client, identity, "board/activity", params).await {
            Ok(activity) => update.activity = Some(activity),
            Err(error) => update.tab_error = Some(error),
        },
        Tab::Inbox => update.tab_error = update.inbox_error,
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
            if matches!(error, "board-disabled" | "board-denied" | "board-missing") {
                // Drop every cached surface when the workspace itself stops
                // being readable, including any outstanding button targets.
                *view = View {
                    expanded: view.expanded,
                    generation: view.generation.wrapping_add(1),
                    ..Default::default()
                };
            }
            view.error = Some(error);
            view.history = Messages::default();
            return;
        }
    };
    view.error = update.tab_error;
    view.inbox_error = update.inbox_error;
    if update.inbox_error.is_some() {
        view.inbox = Messages::default();
    }
    if update.tab_error.is_some() {
        match view.tab {
            Tab::History => view.history = Messages::default(),
            Tab::Activity => view.activity = Activity::default(),
            Tab::Thread => view.thread = Messages::default(),
            Tab::Tasks | Tab::Inbox => {}
        }
    }
    view.summary = Some(Summary::from_page(&update.tasks));
    view.inbox.unread = update.inbox.as_ref().and_then(|data| data.unread);
    if !view.expanded {
        return;
    }
    if view.tab == Tab::Tasks {
        view.page.next = update.tasks.cursor.clone().unwrap_or_default();
        view.tasks = update.tasks;
    }
    if let Some(activity) = update.activity {
        view.activity_page.next = activity.cursor.clone().unwrap_or_default();
        view.activity = activity;
    }
    if let Some(history) = update.history {
        view.history_page.next = history.cursor.clone().unwrap_or_default();
        view.history = history;
    }
    if view.tab == Tab::Inbox
        && let Some(inbox) = update.inbox
    {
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
        view.clear_selection();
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
        // Worker tool progress and elapsed time can change between Board events.
        // Stop the short reconciliation interval as soon as no worker is active.
        let seconds = {
            let state = BOARD.state();
            let view = state.read();
            if view.error.is_none() && view.summary.as_ref().is_some_and(|s| s.counts.claimed > 0) {
                3
            } else {
                60
            }
        };
        tokio::select! {
            _=reader.changed.notified()=>{},
            _=peri_time::sleep(Duration::from_secs(seconds))=>{},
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
            publish(&mut view, &old, result);
            let stale = view.error == Some("board-stale");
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
        if view.tab != Tab::Tasks
            || !view.more
            || view.selected.as_ref() != Some(&id)
            || !matches!(
                (method, view.task(&id).map(|task| task.state.as_str())),
                ("board/reopen", Some("failed")) | ("board/unblock", Some("blocked"))
            )
        {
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
