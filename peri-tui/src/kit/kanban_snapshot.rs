//! Kanban 只读快照：面板状态、2s 轮询与手动刷新。
//!
//! 轮询任务只在面板活跃时运行：面板关闭后下一次 tick 退出；再次打开时由面板
//! effect 重新拉起。全局只允许一个任务，避免重复 poller 叠加请求。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use peri_acp_types::kanban::KanbanSnapshot;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::acp_client::client::AcpTuiClient;
use crate::app::panel_types::PanelKind;
use crate::i18n;
use crate::kit::atoms::{ACP_CLIENT_HANDLE, ACTIVE_PANEL, KANBAN_PANEL};

const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// 面板投影状态。`Disabled` 来自 host 的 `kanban_disabled`，不是传输错误。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum KanbanPanelState {
    #[default]
    Loading,
    Ready(KanbanSnapshot),
    Error {
        message: String,
        path: Option<String>,
    },
    Disabled,
}

struct Poller {
    generation: u64,
    alive: Arc<AtomicBool>,
    cancel: CancellationToken,
}

static KANBAN_POLLER: Mutex<Option<Poller>> = Mutex::new(None);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// 面板挂载时调用；已有存活 poller 则复用，否则启动新任务。
pub fn ensure_poller(client: Arc<AcpTuiClient>) {
    let mut poller = KANBAN_POLLER.lock();
    if poller
        .as_ref()
        .is_some_and(|poller| poller.alive.load(Ordering::SeqCst))
    {
        // 复用的任务可能正在两次 tick 之间；重开面板仍要立即看到一次新快照。
        drop(poller);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move { request_once(&client, true).await });
        }
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        // `element!` 构造（无运行时）不启动后台任务；真实挂载一定有 runtime。
        return;
    };
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::SeqCst);
    let alive = Arc::new(AtomicBool::new(true));
    let cancel = CancellationToken::new();
    *poller = Some(Poller {
        generation,
        alive: Arc::clone(&alive),
        cancel: cancel.clone(),
    });
    handle.spawn(poll_loop(client, generation, alive, cancel));
}

/// 会话边界/面板关闭时立即停止轮询；请求中的一轮返回后不再发布。
pub fn stop_poller() {
    if let Some(poller) = KANBAN_POLLER.lock().take() {
        poller.alive.store(false, Ordering::SeqCst);
        poller.cancel.cancel();
    }
}

/// `r` 手动刷新：只发一轮，不改变轮询任务。
pub fn refresh_now() {
    let Some(client) = ACP_CLIENT_HANDLE.get().cloned() else {
        KANBAN_PANEL.set(KanbanPanelState::Error {
            message: i18n::tr("panel-kanban-no-client"),
            path: None,
        });
        return;
    };
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move { request_once(&client, false).await });
}

async fn poll_loop(
    client: Arc<AcpTuiClient>,
    generation: u64,
    alive: Arc<AtomicBool>,
    cancel: CancellationToken,
) {
    let mut interval = peri_time::interval(POLL_INTERVAL);
    interval.set_missed_tick_behavior(peri_time::MissedTickBehavior::Delay);
    loop {
        if !panel_active() {
            break;
        }
        request_once(&client, true).await;
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = interval.tick() => {}
        }
        if !alive.load(Ordering::SeqCst) {
            break;
        }
    }
    alive.store(false, Ordering::SeqCst);
    let mut poller = KANBAN_POLLER.lock();
    if poller
        .as_ref()
        .is_some_and(|current| current.generation == generation)
    {
        poller.take();
    }
}

async fn request_once(client: &AcpTuiClient, require_active: bool) {
    let Some(identity) = client.stable_session_identity() else {
        if !require_active || panel_active() {
            KANBAN_PANEL.set(KanbanPanelState::Error {
                message: i18n::tr("panel-kanban-no-session"),
                path: None,
            });
        }
        return;
    };
    let result = client
        .send_session_request(
            &identity,
            "kanban/snapshot",
            json!({ "sessionId": identity.0 }),
        )
        .await;
    if client.stable_session_identity().as_ref() != Some(&identity) {
        debug!("kanban snapshot dropped: session identity changed");
        return;
    }
    if require_active && !panel_active() {
        return;
    }
    KANBAN_PANEL.set(state_from_result(result));
}

fn panel_active() -> bool {
    *ACTIVE_PANEL.state().read() == Some(PanelKind::Kanban)
}

fn state_from_result(
    result: Result<Value, peri_acp::transport::types::AcpError>,
) -> KanbanPanelState {
    match result {
        Ok(value) => match serde_json::from_value::<KanbanSnapshot>(value) {
            Ok(snapshot) => KanbanPanelState::Ready(snapshot),
            Err(error) => {
                warn!(error = %error, "kanban snapshot decode failed");
                KanbanPanelState::Error {
                    message: i18n::tr_args(
                        "panel-kanban-decode-error",
                        &[(
                            "message".to_string(),
                            fluent_bundle::FluentValue::from(error.to_string()),
                        )],
                    ),
                    path: None,
                }
            }
        },
        Err(error) if is_disabled(&error) => KanbanPanelState::Disabled,
        Err(error) => KanbanPanelState::Error {
            message: error.message,
            path: error_path(&error.data),
        },
    }
}

fn is_disabled(error: &peri_acp::transport::types::AcpError) -> bool {
    error.code == -32601
        && (error.message.contains("kanban_disabled")
            || error
                .data
                .as_ref()
                .and_then(|data| data.get("kind"))
                .and_then(Value::as_str)
                == Some("kanban_disabled"))
}

/// 解析错误里的文件与行号；面板只显示路径和消息，不显示 task 正文。
fn error_path(data: &Option<Value>) -> Option<String> {
    let data = data.as_ref()?;
    let path = data.get("path")?.as_str()?;
    Some(match data.get("line").and_then(Value::as_u64) {
        Some(line) => format!("{path}:{line}"),
        None => path.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot_json() -> Value {
        json!({
            "revision": 42,
            "goals": [{
                "id": "goal-1",
                "title": "Ship board",
                "status": "active",
                "priority": "P1",
                "updated": "2026-12-10T02:30:00Z",
                "tasks": [{
                    "id": "task-1",
                    "title": "Render",
                    "status": "verifying",
                    "priority": "P0",
                    "assignee": "coder",
                    "dependsOn": [],
                    "attempts": 1,
                    "blockedBy": [],
                    "staleDispatch": true,
                    "items": [{"id": "item-1", "text": "check", "status": "in_progress"}]
                }]
            }]
        })
    }

    #[test]
    fn kanban_snapshot_decodes_camel_case_wire_payload() {
        let state = state_from_result(Ok(snapshot_json()));
        let KanbanPanelState::Ready(snapshot) = state else {
            panic!("expected ready snapshot");
        };
        assert_eq!(snapshot.revision, 42);
        assert_eq!(snapshot.goals[0].title, "Ship board");
        assert_eq!(
            snapshot.goals[0].tasks[0].assignee.as_deref(),
            Some("coder")
        );
        assert!(snapshot.goals[0].tasks[0].stale_dispatch);
        assert_eq!(snapshot.goals[0].tasks[0].items[0].status, "in_progress");
    }

    #[test]
    fn kanban_state_maps_disabled_and_structured_errors() {
        let disabled = peri_acp::transport::types::AcpError::new(-32601, "kanban_disabled");
        assert_eq!(state_from_result(Err(disabled)), KanbanPanelState::Disabled);

        let parse = peri_acp::transport::types::AcpError::new(-32603, "[kanban:parse_error] bad")
            .with_data(json!({"kind":"parse_error","path":"/w/.peri/kanban/goal-1.md","line":12}));
        assert_eq!(
            state_from_result(Err(parse)),
            KanbanPanelState::Error {
                message: "[kanban:parse_error] bad".to_string(),
                path: Some("/w/.peri/kanban/goal-1.md:12".to_string()),
            }
        );
    }

    #[test]
    fn kanban_state_rejects_malformed_snapshot_payload() {
        let state = state_from_result(Ok(json!({"revision": "not-a-number"})));
        assert!(matches!(state, KanbanPanelState::Error { .. }));
    }
}
