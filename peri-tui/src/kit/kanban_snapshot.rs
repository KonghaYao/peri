//! Kanban 只读快照：面板状态与 2s 轮询。
//!
//! 轮询任务只在有消费者时运行：Kanban 面板打开，或 Coordinator 模式激活后
//! footer 显示看板摘要。两者都关闭后下一次 tick 退出；重新需要时由面板
//! effect / 模式事件重新拉起。全局只允许一个任务，避免重复 poller 叠加请求。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use peri_acp_types::kanban::KanbanSnapshot;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::acp_client::client::AcpTuiClient;
use crate::app::panel_types::PanelKind;
use crate::i18n;
use crate::kit::atoms::{ACTIVE_PANEL, KANBAN_PANEL};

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

#[derive(Clone)]
struct Poller {
    generation: u64,
    alive: Arc<AtomicBool>,
    cancel: CancellationToken,
    refresh: Arc<Notify>,
}

static KANBAN_POLLER: Mutex<Option<Poller>> = Mutex::new(None);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

/// 任一消费者（面板/Coordinator footer）需要快照时调用；已有存活 poller
/// 则复用，否则启动新任务。
pub fn ensure_poller(client: Arc<AcpTuiClient>) {
    let mut poller = KANBAN_POLLER.lock();
    if let Some(current) = poller.as_ref().filter(|p| p.alive.load(Ordering::SeqCst)) {
        // 只唤醒原循环；请求进行中收到的多次刷新合并为下一轮。
        current.refresh.notify_one();
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        // `element!` 构造（无运行时）不启动后台任务；真实挂载一定有 runtime。
        return;
    };
    let current = Poller {
        generation: NEXT_GENERATION.fetch_add(1, Ordering::SeqCst),
        alive: Arc::new(AtomicBool::new(true)),
        cancel: CancellationToken::new(),
        refresh: Arc::new(Notify::new()),
    };
    // 首轮也走同一信号，任务首次被调度前的重复挂载只产生一次请求。
    current.refresh.notify_one();
    *poller = Some(current.clone());
    handle.spawn(poll_loop(client, current));
}

/// 会话边界/面板关闭时立即停止轮询；请求中的一轮返回后不再发布。
pub fn stop_poller() {
    if let Some(poller) = KANBAN_POLLER.lock().take() {
        poller.alive.store(false, Ordering::SeqCst);
        poller.cancel.cancel();
    }
}

/// Coordinator 模式关闭后调用：面板仍打开时保留轮询，两个消费者都关闭才停。
///
/// 锁顺序与 [`poller_should_run`] 一致（`KANBAN_POLLER` → 消费者 atom）。
pub fn stop_poller_if_idle() {
    let mut poller = KANBAN_POLLER.lock();
    if consumer_active() {
        return;
    }
    if let Some(poller) = poller.take() {
        poller.alive.store(false, Ordering::SeqCst);
        poller.cancel.cancel();
    }
}

/// 发布看板投影。Coordinator footer 活跃时推进 footer 变更信号；
/// 普通模式只写面板 atom，不触发 MessageArea 重渲染。
pub(crate) fn set_panel_state(state: KanbanPanelState) {
    let footer_active = coordinator_active();
    KANBAN_PANEL.set(state);
    if footer_active {
        crate::kit::atoms::KANBAN_FOOTER_REVISION.set(
            crate::kit::atoms::KANBAN_FOOTER_REVISION
                .get()
                .wrapping_add(1),
        );
    }
}

async fn poll_loop(client: Arc<AcpTuiClient>, poller: Poller) {
    while wait_for_refresh(&poller).await && poller_should_run(poller.generation, &poller.alive) {
        request_once(&client, poller.generation).await;
    }
    poller.alive.store(false, Ordering::SeqCst);
}

// 每轮从上一请求结束起等待，避免首 tick 或慢请求造成连发。
async fn wait_for_refresh(poller: &Poller) -> bool {
    tokio::select! {
        biased;
        _ = poller.cancel.cancelled() => false,
        _ = poller.refresh.notified() => true,
        _ = peri_time::sleep(POLL_INTERVAL) => true,
    }
}

/// 退出判定与 poller 退休必须在 `KANBAN_POLLER` 锁下重新检查面板：
/// `ensure_poller` 只要看到 `alive` 就会复用本任务，若面板在锁外重开，本任务
/// 不能在判定后退出并把注册一并移除，否则重开的面板会失去周期刷新。
///
/// 锁顺序固定为 `KANBAN_POLLER` → `ACTIVE_PANEL` 读锁。`ensure_poller` /
/// `stop_poller` 只取前者；面板 effect 在释放 `ACTIVE_PANEL` 后才调用
/// `ensure_poller`，因此不会反向持有。
fn poller_should_run(generation: u64, alive: &AtomicBool) -> bool {
    let mut poller = KANBAN_POLLER.lock();
    let Some(current) = poller.as_ref() else {
        alive.store(false, Ordering::SeqCst);
        return false;
    };
    // 旧 loop 不得移除 replacement 的注册，也不得替它写 alive。
    if current.generation != generation {
        alive.store(false, Ordering::SeqCst);
        return false;
    }
    if consumer_active() {
        return true;
    }
    let current = poller.take().expect("registration checked above");
    alive.store(false, Ordering::SeqCst);
    current.cancel.cancel();
    false
}

async fn request_once(client: &AcpTuiClient, generation: u64) {
    let Some(identity) = client.stable_session_identity() else {
        // load/attach 期间会话处于 Transitioning：稳定身份尚未发布，等下一 tick。
        // 此时写 no-session 会在 footer 上闪一次持续到下次轮询的假错误。
        if client.current_session_id().is_some() {
            return;
        }
        publish_if_current(
            generation,
            KanbanPanelState::Error {
                message: i18n::tr("panel-kanban-no-session"),
                path: None,
            },
        );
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
    publish_if_current(generation, state_from_result(result));
}

fn publish_if_current(generation: u64, state: KanbanPanelState) {
    // 与 stop/替换共用临界区。同一会话也可能先关闭再重开面板。
    let poller = KANBAN_POLLER.lock();
    if !poller.as_ref().is_some_and(|current| {
        current.generation == generation && current.alive.load(Ordering::SeqCst)
    }) || !consumer_active()
    {
        return;
    }
    // revision 是内容哈希，不能按大小排序。相同投影不唤醒 footer。
    if *KANBAN_PANEL.state().read() != state {
        set_panel_state(state);
    }
}

fn panel_active() -> bool {
    *ACTIVE_PANEL.state().read() == Some(PanelKind::Kanban)
}

fn coordinator_active() -> bool {
    crate::kit::atoms::COORDINATOR_ACTIVE.get()
}

fn consumer_active() -> bool {
    // `Disabled` 是终态：面板/Coordinator 之间的切换不能让它继续轮询，
    // 也不能把关闭态伪装成空看板。
    if matches!(*KANBAN_PANEL.state().read(), KanbanPanelState::Disabled) {
        return false;
    }
    panel_active() || coordinator_active()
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
            .with_data(json!({"kind":"parse_error","path":"/w/board/goal-1.md","line":12}));
        assert_eq!(
            state_from_result(Err(parse)),
            KanbanPanelState::Error {
                message: "[kanban:parse_error] bad".to_string(),
                path: Some("/w/board/goal-1.md:12".to_string()),
            }
        );
    }

    #[test]
    fn kanban_state_rejects_malformed_snapshot_payload() {
        let state = state_from_result(Ok(json!({"revision": "not-a-number"})));
        assert!(matches!(state, KanbanPanelState::Error { .. }));
    }

    #[test]
    fn kanban_state_rejects_snapshot_without_goals() {
        let state = state_from_result(Ok(json!({"revision": 7})));
        assert!(
            matches!(state, KanbanPanelState::Error { .. }),
            "缺 goals 必须显示解码错误，不能当作空看板"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn kanban_refresh_is_delayed_coalesced_and_cancellable() {
        let poller = Poller {
            generation: 1,
            alive: Arc::new(AtomicBool::new(true)),
            cancel: CancellationToken::new(),
            refresh: Arc::new(Notify::new()),
        };
        let started = tokio::time::Instant::now();
        poller.refresh.notify_one(); // 首轮
        poller.refresh.notify_one(); // 首次调度前重开
        assert!(wait_for_refresh(&poller).await);
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(wait_for_refresh(&poller).await);
        assert!(started.elapsed() >= POLL_INTERVAL);
        let now = tokio::time::Instant::now();
        poller.refresh.notify_one();
        poller.refresh.notify_one();
        assert!(wait_for_refresh(&poller).await);
        assert_eq!(now.elapsed(), Duration::ZERO);
        assert!(wait_for_refresh(&poller).await);
        assert!(now.elapsed() >= POLL_INTERVAL);
        poller.refresh.notify_one();
        poller.cancel.cancel();
        assert!(!wait_for_refresh(&poller).await);
    }

    #[test]
    #[serial_test::serial]
    fn kanban_only_current_changed_snapshot_wakes_footer() {
        use crate::kit::atoms::{COORDINATOR_ACTIVE, KANBAN_FOOTER_REVISION};

        let saved_coordinator = COORDINATOR_ACTIVE.get();
        let saved_revision = KANBAN_FOOTER_REVISION.get();
        let saved_kanban = KANBAN_PANEL.state().read().clone();
        let saved_poller = KANBAN_POLLER.lock().replace(Poller {
            generation: 2,
            alive: Arc::new(AtomicBool::new(true)),
            cancel: CancellationToken::new(),
            refresh: Arc::new(Notify::new()),
        });
        COORDINATOR_ACTIVE.set(true);
        KANBAN_PANEL.set(KanbanPanelState::Loading);
        let ready = state_from_result(Ok(snapshot_json()));
        publish_if_current(2, ready.clone());
        publish_if_current(1, KanbanPanelState::Disabled);
        publish_if_current(2, ready.clone());
        assert_eq!(*KANBAN_PANEL.state().read(), ready);
        assert_eq!(KANBAN_FOOTER_REVISION.get(), saved_revision.wrapping_add(1));

        *KANBAN_POLLER.lock() = saved_poller;
        KANBAN_PANEL.set(saved_kanban);
        COORDINATOR_ACTIVE.set(saved_coordinator);
        KANBAN_FOOTER_REVISION.set(saved_revision);
    }

    #[test]
    #[serial_test::serial]
    fn kanban_poller_gate_rechecks_active_panel_under_lock() {
        let saved_panel = *ACTIVE_PANEL.state().read();
        *KANBAN_POLLER.lock() = Some(Poller {
            generation: 1,
            alive: Arc::new(AtomicBool::new(true)),
            cancel: CancellationToken::new(),
            refresh: Arc::new(Notify::new()),
        });
        let alive = AtomicBool::new(true);

        // 面板在退出判定与退休之间重开：必须继续轮询并保留注册。
        *ACTIVE_PANEL.state().write() = Some(PanelKind::Kanban);
        assert!(poller_should_run(1, &alive));
        assert!(alive.load(Ordering::SeqCst));
        assert_eq!(
            KANBAN_POLLER
                .lock()
                .as_ref()
                .map(|poller| poller.generation),
            Some(1)
        );

        // 面板确实关闭：在同一把锁下退休，重开时 ensure_poller 才能新建任务。
        *ACTIVE_PANEL.state().write() = None;
        assert!(!poller_should_run(1, &alive));
        assert!(!alive.load(Ordering::SeqCst));
        assert!(KANBAN_POLLER.lock().is_none());

        *ACTIVE_PANEL.state().write() = saved_panel;
    }

    #[test]
    #[serial_test::serial]
    fn kanban_poller_gate_keeps_running_for_coordinator_footer() {
        use crate::kit::atoms::COORDINATOR_ACTIVE;

        let saved_panel = *ACTIVE_PANEL.state().read();
        let saved_coordinator = COORDINATOR_ACTIVE.get();
        *KANBAN_POLLER.lock() = Some(Poller {
            generation: 3,
            alive: Arc::new(AtomicBool::new(true)),
            cancel: CancellationToken::new(),
            refresh: Arc::new(Notify::new()),
        });
        let alive = AtomicBool::new(true);

        *ACTIVE_PANEL.state().write() = None;
        COORDINATOR_ACTIVE.set(true);
        assert!(
            poller_should_run(3, &alive),
            "Coordinator 激活时 footer 需要快照，轮询必须继续"
        );

        COORDINATOR_ACTIVE.set(false);
        assert!(!poller_should_run(3, &alive));
        assert!(KANBAN_POLLER.lock().is_none());

        *ACTIVE_PANEL.state().write() = saved_panel;
        COORDINATOR_ACTIVE.set(saved_coordinator);
    }

    #[test]
    #[serial_test::serial]
    fn stop_poller_if_idle_respects_open_panel() {
        use crate::kit::atoms::COORDINATOR_ACTIVE;

        let saved_panel = *ACTIVE_PANEL.state().read();
        let saved_coordinator = COORDINATOR_ACTIVE.get();
        let cancel = CancellationToken::new();
        *KANBAN_POLLER.lock() = Some(Poller {
            generation: 4,
            alive: Arc::new(AtomicBool::new(true)),
            cancel: cancel.clone(),
            refresh: Arc::new(Notify::new()),
        });

        *ACTIVE_PANEL.state().write() = Some(PanelKind::Kanban);
        COORDINATOR_ACTIVE.set(false);
        stop_poller_if_idle();
        assert!(
            KANBAN_POLLER.lock().is_some(),
            "面板仍打开时不得因 coordinator 关闭停止轮询"
        );

        *ACTIVE_PANEL.state().write() = None;
        stop_poller_if_idle();
        assert!(KANBAN_POLLER.lock().is_none());
        assert!(cancel.is_cancelled());

        *ACTIVE_PANEL.state().write() = saved_panel;
        COORDINATOR_ACTIVE.set(saved_coordinator);
    }

    #[test]
    #[serial_test::serial]
    fn panel_publish_only_wakes_message_area_when_footer_active() {
        use crate::kit::atoms::{COORDINATOR_ACTIVE, KANBAN_FOOTER_REVISION};

        let saved_panel = *ACTIVE_PANEL.state().read();
        let saved_coordinator = COORDINATOR_ACTIVE.get();
        let saved_revision = KANBAN_FOOTER_REVISION.get();
        let saved_kanban = KANBAN_PANEL.state().read().clone();

        COORDINATOR_ACTIVE.set(false);
        let before = KANBAN_FOOTER_REVISION.get();
        set_panel_state(KanbanPanelState::Loading);
        assert_eq!(
            KANBAN_FOOTER_REVISION.get(),
            before,
            "普通模式下面板刷新不得触发 MessageArea 重渲染"
        );

        COORDINATOR_ACTIVE.set(true);
        set_panel_state(KanbanPanelState::Loading);
        assert_eq!(
            KANBAN_FOOTER_REVISION.get(),
            before.wrapping_add(1),
            "Coordinator 激活时 footer 必须跟随快照刷新"
        );

        *ACTIVE_PANEL.state().write() = saved_panel;
        COORDINATOR_ACTIVE.set(saved_coordinator);
        KANBAN_FOOTER_REVISION.set(saved_revision);
        *KANBAN_PANEL.state().write() = saved_kanban;
    }

    #[test]
    #[serial_test::serial]
    fn kanban_stale_poller_cannot_retire_replacement() {
        let replacement_cancel = CancellationToken::new();
        *KANBAN_POLLER.lock() = Some(Poller {
            generation: 2,
            alive: Arc::new(AtomicBool::new(true)),
            cancel: replacement_cancel.clone(),
            refresh: Arc::new(Notify::new()),
        });
        let old_alive = AtomicBool::new(true);

        assert!(!poller_should_run(1, &old_alive));
        assert!(!old_alive.load(Ordering::SeqCst));
        assert_eq!(
            KANBAN_POLLER
                .lock()
                .as_ref()
                .map(|poller| poller.generation),
            Some(2),
            "旧 loop 不得移除新 poller 的注册"
        );
        assert!(
            !replacement_cancel.is_cancelled(),
            "旧 loop 不得取消 replacement"
        );

        *KANBAN_POLLER.lock() = None;
    }

    #[test]
    #[serial_test::serial]
    fn kanban_disabled_panel_is_not_a_consumer_and_retires_poller() {
        use crate::kit::atoms::COORDINATOR_ACTIVE;

        let saved_panel = *ACTIVE_PANEL.state().read();
        let saved_coordinator = COORDINATOR_ACTIVE.get();
        let saved_kanban = KANBAN_PANEL.state().read().clone();

        *ACTIVE_PANEL.state().write() = Some(PanelKind::Kanban);
        COORDINATOR_ACTIVE.set(false);
        KANBAN_PANEL.set(KanbanPanelState::Disabled);
        assert!(!consumer_active(), "Disabled 不得继续轮询");
        assert!(
            !consumer_active_with_coordinator(true),
            "Coordinator 激活也不能让 Disabled 继续轮询"
        );

        let cancel = CancellationToken::new();
        *KANBAN_POLLER.lock() = Some(Poller {
            generation: 9,
            alive: Arc::new(AtomicBool::new(true)),
            cancel: cancel.clone(),
            refresh: Arc::new(Notify::new()),
        });
        let alive = AtomicBool::new(true);
        assert!(!poller_should_run(9, &alive));
        assert!(KANBAN_POLLER.lock().is_none());
        assert!(cancel.is_cancelled());

        for state in [
            KanbanPanelState::Loading,
            KanbanPanelState::Ready(KanbanSnapshot {
                revision: 0,
                goals: Vec::new(),
            }),
            KanbanPanelState::Error {
                message: "boom".to_string(),
                path: None,
            },
        ] {
            KANBAN_PANEL.set(state);
            assert!(consumer_active(), "非 Disabled 状态必须保持原有轮询语义");
        }

        *ACTIVE_PANEL.state().write() = saved_panel;
        COORDINATOR_ACTIVE.set(saved_coordinator);
        *KANBAN_PANEL.state().write() = saved_kanban;
    }

    fn consumer_active_with_coordinator(enabled: bool) -> bool {
        use crate::kit::atoms::COORDINATOR_ACTIVE;

        let saved = COORDINATOR_ACTIVE.get();
        COORDINATOR_ACTIVE.set(enabled);
        let active = consumer_active();
        COORDINATOR_ACTIVE.set(saved);
        active
    }
}
