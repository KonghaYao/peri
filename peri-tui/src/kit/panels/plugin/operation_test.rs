use super::AcpTuiClient;
use super::Arc;
use super::Duration;
use super::Event;
use super::KeyCode;
use super::OPERATION_TIMEOUT;
use super::OperationOutcome;
use super::OperationScope;
use super::OperationState;
use super::OperationTicket;
use super::PluginOperation;
use super::PluginSummary;
use super::Rect;
use super::State;
use super::Value;
use super::json;

use peri_acp::transport::AcpTransport;
use peri_acp::transport::types::AcpError;
use peri_acp::transport::types::IncomingMessage;
use ratatui_kit::crossterm::event::{
    KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use serial_test::serial;

struct SessionGuard(String, u64);

impl SessionGuard {
    fn new() -> Self {
        let guard = Self(
            ACTIVE_SESSION_ID.state().read().clone(),
            BRIDGE_RESET_COUNTER.get(),
        );
        *ACTIVE_SESSION_ID.state().write() = "plugin-operation-session".into();
        guard
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        *ACTIVE_SESSION_ID.state().write() = self.0.clone();
        BRIDGE_RESET_COUNTER.set(self.1);
    }
}

fn plugin(scope: &str) -> PluginSummary {
    PluginSummary {
        name: "compiler".into(),
        marketplace: "tools".into(),
        install_scope: Some(scope.into()),
        toggle_supported: Some(true),
        ..Default::default()
    }
}

#[test]
fn keyboard_and_mouse_select_the_same_semantic_request_for_all_scopes() {
    let area = Rect::new(4, 7, 60, 30);
    for scope in ["user", "project", "local"] {
        for enabled in [false, true] {
            let mut plugin = plugin(scope);
            plugin.enabled = enabled;
            let actions = crate::kit::panels::plugin::action_list(enabled);
            {
                let iteration_items = actions.iter().copied().enumerate();
                for (index, action) in iteration_items {
                    let key = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                    let mouse = Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: area.x + 2,
                        row: area.y + 1 + 16 + index as u16,
                        modifiers: KeyModifiers::NONE,
                    });
                    let key_index = super::detail_action_index(&key, Some(area), &plugin, index).expect("keyboard and mouse select the same semantic request for all scopes: the detail_action_index fixture operation uses valid inputs");
                    let mouse_index = super::detail_action_index(&mouse, Some(area), &plugin, 0).expect("keyboard and mouse select the same semantic request for all scopes: the detail_action_index fixture operation uses valid inputs");
                    assert_eq!(key_index, mouse_index);
                    assert_eq!(actions[key_index], action);
                    assert_eq!(
                        PluginOperation::installed(actions[key_index], &plugin),
                        PluginOperation::installed(actions[mouse_index], &plugin),
                    );
                    if action != "back" {
                        let operation = PluginOperation::installed(action, &plugin).expect("keyboard and mouse select the same semantic request for all scopes: the installed fixture operation uses valid inputs");
                        let (method, expected) = match action {
                            "enable" | "disable" => (
                                "plugin/toggle",
                                json!({
                                    "pluginId": "compiler@tools", "scope": scope, "enable": action == "enable",
                                }),
                            ),
                            "uninstall" => (
                                "plugin/uninstall",
                                json!({"pluginId": "compiler@tools", "scope": scope}),
                            ),
                            "update" => (
                                "plugin/update",
                                json!({"pluginId": "compiler@tools", "scope": scope}),
                            ),
                            _ => unreachable!(),
                        };
                        assert_eq!(operation.method, method);
                        assert_eq!(operation.params, expected);
                    }
                }
            }
        }
    }
}

#[test]
fn old_session_completion_cannot_clear_a_new_pending_operation() {
    let mut state = OperationState::default();
    let first = state.begin(
        PluginOperation::installed("enable", &plugin("local")).expect("old session completion cannot clear a new pending operation: the installed fixture operation uses valid inputs"),
        OperationScope::default(),
    );
    let second = state.begin(
        PluginOperation::installed("update", &plugin("local")).expect("old session completion cannot clear a new pending operation: the installed fixture operation uses valid inputs"),
        OperationScope::new("another-session", 0),
    );
    assert!(!state.complete(
        &first,
        OperationOutcome::Failed {
            reason: "late failure".into()
        }
    ));
    assert_eq!(state.pending_action(), Some("update"));
    assert!(state.complete(&second, OperationOutcome::Succeeded));
    assert!(state.pending_action().is_none());
    assert!(state.error.is_none());
}

#[test]
fn installed_mutations_require_a_writable_scope_and_explicit_capability() {
    for scope in [None, Some("session"), Some(""), Some("workspace")] {
        let mut summary = plugin("user");
        summary.install_scope = scope.map(str::to_string);
        for action in ["enable", "disable", "uninstall", "update"] {
            assert_eq!(
                PluginOperation::installed(action, &summary).expect_err("installed mutations require a writable scope and explicit capability: the invalid fixture must be rejected"),
                crate::i18n::tr("panel-plugin-management-unsupported"),
            );
        }
    }
    for capability in [None, Some(false)] {
        let mut summary = plugin("project");
        summary.toggle_supported = capability;
        for action in ["enable", "disable", "uninstall", "update"] {
            assert!(PluginOperation::installed(action, &summary).is_err());
        }
    }
    for scope in ["user", "project", "local"] {
        for action in ["enable", "disable", "uninstall", "update"] {
            let operation = PluginOperation::installed(action, &plugin(scope)).expect("installed mutations require a writable scope and explicit capability: the installed fixture operation uses valid inputs");
            assert_eq!(operation.params["scope"], scope);
            if matches!(action, "enable" | "disable") {
                assert_eq!(operation.params["enable"], action == "enable");
            } else {
                assert!(operation.params.get("enable").is_none());
            }
        }
    }
}

#[test]
fn marketplace_operations_encode_host_catalog_intent_without_project_paths() {
    for (operation, method, action, params) in [
        (
            PluginOperation::marketplace_add("owner/tools".into()),
            "marketplace/add",
            "add_marketplace",
            json!({"source": "owner/tools"}),
        ),
        (
            PluginOperation::marketplace_remove("tools".into()),
            "marketplace/remove",
            "delete_marketplace",
            json!({"name": "tools"}),
        ),
        (
            PluginOperation::marketplace_refresh("tools".into()),
            "marketplace/refresh",
            "refresh_marketplace",
            json!({"name": "tools"}),
        ),
    ] {
        assert_eq!(operation.method, method);
        assert_eq!(operation.action, action);
        assert_eq!(operation.params, params);
    }
}

#[tokio::test]
#[serial]
async fn marketplace_requests_preserve_ticket_context_and_surface_backend_failures() {
    let _guard = SessionGuard::new();
    for operation in [
        PluginOperation::marketplace_add("owner/tools".into()),
        PluginOperation::marketplace_remove("tools".into()),
        PluginOperation::marketplace_refresh("tools".into()),
    ] {
        let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
        let (client, notification_tx, _notification_rx) = AcpTuiClient::new(transport);
        client.force_stable_for_test("plugin-operation-session", true);
        client.spawn_pump(notification_tx);
        let state = Arc::new(parking_lot::Mutex::new(OperationState::default()));
        let ticket = state
            .lock()
            .begin(operation.clone(), super::super::current_scope());
        let complete_state = state.clone();
        let task = super::launch(
            ticket,
            operation.clone(),
            Some(Arc::new(client)),
            move |ticket, outcome| {
                complete_state.lock().complete(ticket, outcome);
                None
            },
        );
        let incoming = tokio::time::timeout(Duration::from_secs(2), server.recv())
            .await
            .expect("marketplace requests preserve ticket context and surface backend failures: fixture task and request must complete successfully")
            .expect("marketplace requests preserve ticket context and surface backend failures: fixture task and request must complete successfully");
        let IncomingMessage::Request { id, method, params } = incoming else {
            panic!("expected marketplace request");
        };
        assert_eq!(method, operation.method);
        let mut expected = operation.params;
        expected["sessionId"] = json!("plugin-operation-session");
        assert_eq!(params, expected);
        server
            .send_response(id, Err(AcpError::new(-32603, "catalog persistence failed")))
            .await
            .expect("marketplace requests preserve ticket context and surface backend failures: fixture task and request must complete successfully");
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("marketplace requests preserve ticket context and surface backend failures: fixture task and request must complete successfully")
            .expect("marketplace requests preserve ticket context and surface backend failures: fixture task and request must complete successfully");
        assert!(state.lock().pending_action().is_none());
        assert!(
            state
                .lock()
                .error
                .as_ref()
                .expect("marketplace requests preserve ticket context and surface backend failures: the fixture mutex must remain unpoisoned")
                .contains("catalog persistence failed")
        );
    }
}

#[tokio::test]
#[serial]
async fn missing_client_leaves_loading_and_preserves_visible_error() {
    let _guard = SessionGuard::new();
    let state = Arc::new(parking_lot::Mutex::new(OperationState::default()));
    let operation = PluginOperation::installed("enable", &plugin("user")).expect("missing client leaves loading and preserves visible error: the installed fixture operation uses valid inputs");
    let ticket = state
        .lock()
        .begin(operation.clone(), super::super::current_scope());
    let complete_state = state.clone();
    super::launch(ticket, operation, None, move |ticket, outcome| {
        complete_state.lock().complete(ticket, outcome);
        None
    })
    .await
    .expect("missing client leaves loading and preserves visible error: fixture task and request must complete successfully");
    assert!(state.lock().pending_action().is_none());
    assert_eq!(
        state.lock().error.as_deref(),
        Some("ACP client not available")
    );
}

async fn wire_result(response: Result<Value, AcpError>, late: bool) -> Option<String> {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _notification_rx) = AcpTuiClient::new(transport);
    client.force_stable_for_test("plugin-operation-session", true);
    client.spawn_pump(notification_tx);
    let state = Arc::new(parking_lot::Mutex::new(OperationState::default()));
    let operation = PluginOperation::installed("disable", &plugin("project"))
        .expect("wire result: the installed fixture operation uses valid inputs");
    let ticket = state
        .lock()
        .begin(operation.clone(), super::super::current_scope());
    let complete_state = state.clone();
    let task = super::launch(
        ticket,
        operation,
        Some(Arc::new(client)),
        move |ticket, outcome| {
            complete_state.lock().complete(ticket, outcome);
            None
        },
    );
    let incoming = tokio::time::timeout(Duration::from_secs(2), server.recv())
        .await
        .expect("wire result: fixture task and request must complete successfully")
        .expect("wire result: fixture task and request must complete successfully");
    let IncomingMessage::Request { id, method, params } = incoming else {
        panic!("expected request");
    };
    assert_eq!(method, "plugin/toggle");
    assert_eq!(params["sessionId"], "plugin-operation-session");
    assert_eq!(params["scope"], "project");
    assert_eq!(params["enable"], false);
    if late {
        BRIDGE_RESET_COUNTER.set(BRIDGE_RESET_COUNTER.get().wrapping_add(1));
        state.lock().reset_session(super::super::current_scope());
    }
    server
        .send_response(id, response)
        .await
        .expect("wire result: fixture task and request must complete successfully");
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("wire result: fixture task and request must complete successfully")
        .expect("wire result: fixture task and request must complete successfully");
    assert!(state.lock().pending_action().is_none());
    state.lock().error.clone()
}

#[tokio::test]
#[serial]
async fn success_clears_pending_without_waiting_for_a_keyboard_event() {
    let _guard = SessionGuard::new();
    assert_eq!(wire_result(Ok(json!({"success": true})), false).await, None);
}

#[tokio::test]
#[serial]
async fn server_failure_clears_pending_and_exposes_actual_error() {
    let _guard = SessionGuard::new();
    let error = wire_result(
        Err(AcpError::new(-32603, "settings permission denied")),
        false,
    )
    .await
    .expect("server failure clears pending and exposes actual error: fixture task and request must complete successfully");
    assert!(error.contains("settings permission denied"));
}

#[tokio::test]
#[serial]
async fn late_same_session_reset_response_is_discarded() {
    let _guard = SessionGuard::new();
    assert_eq!(
        wire_result(Err(AcpError::new(-32603, "old session error")), true).await,
        None
    );
}

pub(crate) struct MountedPanel {
    pub operation: State<OperationState>,
    pub selected: State<usize>,
    pub highlighted_plugin: State<Option<super::super::InstalledIdentity>>,
    pub active_tab: State<crate::kit::atoms::PluginViewTab>,
    pub discover: State<super::super::discover::DiscoverState>,
    pub action_index: State<usize>,
    pub confirm_action: State<Option<String>>,
    pub marketplace_confirmation: State<Option<super::super::MarketplaceIdentity>>,
    pub detail_plugin: State<Option<super::super::InstalledIdentity>>,
    pub marketplace_detail: State<Option<super::super::MarketplaceIdentity>>,
    pub marketplace_detail_action: State<usize>,
    pub add_marketplace_input: State<peri_tui_components::textarea::TextAreaState>,
    pub add_marketplace_active: State<bool>,
}

type MountVisitor = Option<Box<dyn FnOnce(MountedPanel)>>;

thread_local! {
    static MOUNT_VISITOR: std::cell::RefCell<MountVisitor> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn visit_mounted_panel(panel: MountedPanel) {
    let visitor = MOUNT_VISITOR.with(|slot| slot.borrow_mut().take());
    if let Some(visitor) = visitor {
        visitor(panel);
    }
}

impl MountedPanel {
    /// 只走 High handler（Discover 搜索框 / marketplace add）——弹窗让路守卫所在层。
    fn search_event(&self, event: Event) -> ratatui_kit::EventResult {
        use super::super::search_handler;
        search_handler::handle_search_event(
            event,
            &super::super::current_scope(),
            None,
            self.active_tab,
            self.discover,
            self.detail_plugin,
            self.marketplace_detail,
            self.marketplace_detail_action,
            self.confirm_action,
            self.marketplace_confirmation,
            self.operation,
            self.add_marketplace_input,
            self.add_marketplace_active,
        )
    }

    pub(crate) fn event(&self, event: Event) -> ratatui_kit::EventResult {
        use super::super::panel_handler;
        use ratatui_kit::EventResult;
        let result = self.search_event(event.clone());
        if matches!(result, EventResult::Consumed) {
            return result;
        }
        panel_handler::handle_panel_event(
            event,
            &super::super::current_scope(),
            None,
            self.selected,
            self.highlighted_plugin,
            self.active_tab,
            self.discover,
            self.action_index,
            self.confirm_action,
            self.marketplace_confirmation,
            self.operation,
            self.detail_plugin,
            self.marketplace_detail,
            self.marketplace_detail_action,
            self.add_marketplace_input,
            self.add_marketplace_active,
        )
    }

    fn start(
        &self,
        client: Arc<AcpTuiClient>,
        operation: PluginOperation,
    ) -> (OperationTicket, tokio::task::JoinHandle<()>) {
        let ticket = self
            .operation
            .write()
            .begin(operation.clone(), super::super::current_scope());
        let state = self.operation;
        let task = super::launch(
            ticket.clone(),
            operation,
            Some(client),
            move |ticket, outcome| {
                if let Some(mut state) = state.try_write() {
                    state.complete(ticket, outcome);
                    None
                } else {
                    Some(outcome)
                }
            },
        );
        (ticket, task)
    }
}

pub(crate) fn mount_panel(visitor: impl FnOnce(MountedPanel) + 'static) -> String {
    mount_panel_frames(1, visitor)
}

pub(crate) fn mount_panel_frames(
    frames: usize,
    visitor: impl FnOnce(MountedPanel) + 'static,
) -> String {
    let _catalog_guard = super::super::data::empty_catalog_for_test();
    use crate::app::panel_types::PanelKind;
    use crate::kit::atoms::{ACTIVE_PANEL, OPEN_PANELS};
    use ratatui_kit::prelude::*;
    struct PanelGuard(Option<PanelKind>, Vec<PanelKind>);
    impl Drop for PanelGuard {
        fn drop(&mut self) {
            ACTIVE_PANEL.set(self.0);
            OPEN_PANELS.set(std::mem::take(&mut self.1));
        }
    }
    let _guard = PanelGuard(ACTIVE_PANEL.get(), OPEN_PANELS.state().read().clone());
    ACTIVE_PANEL.set(None);
    OPEN_PANELS.set(Vec::new());
    crate::kit::panel_registry::open_panel(PanelKind::Plugin);
    MOUNT_VISITOR.with(|slot| {
        assert!(slot.borrow().is_none());
        *slot.borrow_mut() = Some(Box::new(visitor));
    });
    let buffer = ratatui_kit::test_util::render_frames(
        element!(super::super::PluginPanel()),
        160,
        40,
        frames,
    );
    buffer.content.iter().map(|cell| cell.symbol()).collect()
}

fn paused_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("paused runtime: isolated fixture workspace must remain accessible")
}

fn controlled_client() -> (
    Arc<AcpTuiClient>,
    peri_acp::transport::mpsc::MpscServerTransport,
) {
    let (transport, server) = peri_acp::transport::mpsc::mpsc_transport_pair();
    let (client, notification_tx, _notification_rx) = AcpTuiClient::new(transport);
    client.force_stable_for_test("plugin-operation-session", false);
    client.spawn_pump(notification_tx);
    (Arc::new(client), server)
}

async fn mutation_request(
    server: &peri_acp::transport::mpsc::MpscServerTransport,
    method: &str,
) -> peri_acp::transport::types::RequestId {
    let incoming = tokio::time::timeout(Duration::from_secs(2), server.recv())
        .await
        .expect("mutation request: fixture task and request must complete successfully")
        .expect("mutation request: fixture task and request must complete successfully");
    let IncomingMessage::Request {
        id,
        method: actual,
        params,
    } = incoming
    else {
        panic!("expected mutation request");
    };
    assert_eq!(actual, method);
    assert_eq!(params["sessionId"], "plugin-operation-session");
    id
}

#[test]
#[serial]
fn mounted_mutations_without_responses_timeout_with_unknown_outcome() {
    let _guard = SessionGuard::new();
    crate::i18n::init(Some("en"));
    for operation in [
        PluginOperation::installed("enable", &plugin("user")).expect("mounted mutations without responses timeout with unknown outcome: the installed fixture operation uses valid inputs"),
        PluginOperation::installed("uninstall", &plugin("user")).expect("mounted mutations without responses timeout with unknown outcome: the installed fixture operation uses valid inputs"),
        PluginOperation::installed("update", &plugin("user")).expect("mounted mutations without responses timeout with unknown outcome: the installed fixture operation uses valid inputs"),
        PluginOperation::install("compiler".into(), "tools".into(), "project"),
        PluginOperation::marketplace_add("owner/tools".into()),
        PluginOperation::marketplace_remove("tools".into()),
        PluginOperation::marketplace_refresh("tools".into()),
    ] {
        let text = mount_panel(move |panel| {
            paused_runtime().block_on(async {
                let (client, server) = controlled_client();
                let (_, task) = panel.start(client, operation.clone());
                mutation_request(&server, operation.method).await;
                assert_eq!(
                    panel.operation.read().pending_action(),
                    Some(operation.action)
                );
                tokio::time::advance(OPERATION_TIMEOUT).await;
                task.await.expect("mounted mutations without responses timeout with unknown outcome: fixture task and request must complete successfully");
                assert!(panel.operation.read().pending_action().is_none());
                assert!(
                    panel
                        .operation
                        .read()
                        .error
                        .as_ref()
                        .expect("mounted mutations without responses timeout with unknown outcome: the fixture storage and layout must support the requested operation")
                        .contains("outcome unknown")
                );
                assert!(
                    tokio::time::timeout(Duration::from_millis(1), server.recv())
                        .await
                        .is_err()
                );
            });
        });
        assert!(text.contains("outcome unknown"));
        assert!(!text.contains("operation failed"));
    }
}

#[test]
#[serial]
fn mounted_late_timeout_response_cannot_clear_new_pending_ticket() {
    let _guard = SessionGuard::new();
    mount_panel(|panel| {
        paused_runtime().block_on(async {
            let (client, server) = controlled_client();
            let (old, old_task) = panel.start(
                client.clone(),
                PluginOperation::installed("disable", &plugin("project")).expect("mounted late timeout response cannot clear new pending ticket: the installed fixture operation uses valid inputs"),
            );
            let old_id = mutation_request(&server, "plugin/toggle").await;
            tokio::time::advance(OPERATION_TIMEOUT).await;
            old_task.await.expect("mounted late timeout response cannot clear new pending ticket: fixture task and request must complete successfully");
            let (new, new_task) = panel.start(
                client,
                PluginOperation::installed("update", &plugin("project")).expect("mounted late timeout response cannot clear new pending ticket: the installed fixture operation uses valid inputs"),
            );
            let new_id = mutation_request(&server, "plugin/update").await;
            server
                .send_response(old_id, Ok(json!({"success": true})))
                .await
                .expect("mounted late timeout response cannot clear new pending ticket: fixture task and request must complete successfully");
            tokio::task::yield_now().await;
            assert!(!panel.operation.write().complete(
                &old,
                OperationOutcome::Failed {
                    reason: "late failure".into()
                }
            ));
            assert_eq!(panel.operation.read().pending_action(), Some("update"));
            assert!(panel.operation.read().error.is_none());
            assert_eq!(
                panel.operation.read().gate.pending_generation(),
                Some(new.generation())
            );
            server
                .send_response(new_id, Ok(json!({"success": true})))
                .await
                .expect("mounted late timeout response cannot clear new pending ticket: fixture task and request must complete successfully");
            new_task.await.expect("mounted late timeout response cannot clear new pending ticket: fixture task and request must complete successfully");
            assert!(panel.operation.read().pending_action().is_none());
        });
    });
}

#[test]
#[serial]
fn mounted_escape_cancels_only_client_wait_then_allows_panel_exit() {
    let _guard = SessionGuard::new();
    use crate::kit::atoms::{ACTIVE_PANEL, PluginViewTab};
    // 前置条件：无弹窗占用前景——弹窗打开时 Esc 归弹窗（focus_router 目标优先级
    // Popup > Panel），本用例断言的是无弹窗语义。原子在测试间共享，前序用例可能
    // 留下 POPUP_KIND=Some（谁设谁清尚未收敛），故这里显式声明。
    *crate::kit::atoms::POPUP_KIND.state().write() = None;
    for tab in [
        PluginViewTab::Installed,
        PluginViewTab::Discover,
        PluginViewTab::Marketplaces,
    ] {
        mount_panel(move |panel| {
            *panel.active_tab.write() = tab;
            paused_runtime().block_on(async {
                let (client, server) = controlled_client();
                let (old, task) = panel.start(
                    client.clone(),
                    PluginOperation::installed("enable", &plugin("local")).expect("mounted escape cancels only client wait then allows panel exit: the installed fixture operation uses valid inputs"),
                );
                let old_id = mutation_request(&server, "plugin/toggle").await;
                let escape = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                assert!(matches!(
                    panel.event(escape.clone()),
                    ratatui_kit::EventResult::Consumed
                ));
                task.await.expect("mounted escape cancels only client wait then allows panel exit: fixture task and request must complete successfully");
                assert!(panel.operation.read().pending_action().is_none());
                assert!(old.is_cancelled());
                assert!(
                    panel
                        .operation
                        .read()
                        .error
                        .as_ref()
                        .expect("mounted escape cancels only client wait then allows panel exit: the fixture storage and layout must support the requested operation")
                        .contains("outcome unknown")
                );
                assert!(ACTIVE_PANEL.get().is_some());
                assert!(
                    tokio::time::timeout(Duration::from_millis(1), server.recv())
                        .await
                        .is_err()
                );
                let (_, next_task) = panel.start(
                    client,
                    PluginOperation::installed("update", &plugin("local")).expect("mounted escape cancels only client wait then allows panel exit: the installed fixture operation uses valid inputs"),
                );
                let new_id = mutation_request(&server, "plugin/update").await;
                server
                    .send_response(old_id, Ok(json!({"success": true})))
                    .await
                    .expect("mounted escape cancels only client wait then allows panel exit: fixture task and request must complete successfully");
                tokio::task::yield_now().await;
                assert_eq!(panel.operation.read().pending_action(), Some("update"));
                server
                    .send_response(new_id, Ok(json!({"success": true})))
                    .await
                    .expect("mounted escape cancels only client wait then allows panel exit: fixture task and request must complete successfully");
                next_task.await.expect("mounted escape cancels only client wait then allows panel exit: fixture task and request must complete successfully");
                panel.event(escape);
                assert!(ACTIVE_PANEL.get().is_none());
            });
        });
    }
}

#[test]
#[serial]
fn mounted_same_session_reload_isolates_real_client_generation() {
    let _guard = SessionGuard::new();
    mount_panel(|panel| {
        paused_runtime().block_on(async {
            let (client, server) = controlled_client();
            let original = client.stable_session_identity().expect("mounted same session reload isolates real client generation: the stable_session_identity fixture operation uses valid inputs");
            let reset = BRIDGE_RESET_COUNTER.get();
            let (_, old_task) = panel.start(
                client.clone(),
                PluginOperation::installed("disable", &plugin("user")).expect("mounted same session reload isolates real client generation: the installed fixture operation uses valid inputs"),
            );
            let old_id = mutation_request(&server, "plugin/toggle").await;
            let loader = client.clone();
            let load = tokio::spawn(async move {
                loader
                    .load_session("plugin-operation-session", "/tmp", None)
                    .await
            });
            let load_id = mutation_request(&server, "session/resume").await;
            server.send_response(load_id, Ok(json!({}))).await.expect("mounted same session reload isolates real client generation: fixture task and request must complete successfully");
            load.await.expect("mounted same session reload isolates real client generation: fixture task and request must complete successfully").expect("mounted same session reload isolates real client generation: fixture task and request must complete successfully");
            assert_ne!(client.stable_session_identity().expect("mounted same session reload isolates real client generation: the stable_session_identity fixture operation uses valid inputs"), original);
            assert_eq!(BRIDGE_RESET_COUNTER.get(), reset);
            server
                .send_response(old_id, Ok(json!({"success": true})))
                .await
                .expect("mounted same session reload isolates real client generation: fixture task and request must complete successfully");
            old_task.await.expect("mounted same session reload isolates real client generation: fixture task and request must complete successfully");
            assert!(panel.operation.read().pending_action().is_none());
            assert!(
                panel
                    .operation
                    .read()
                    .error
                    .as_ref()
                    .expect("mounted same session reload isolates real client generation: the fixture storage and layout must support the requested operation")
                    .contains("outcome unknown")
            );
        });
    });
}

#[test]
#[serial]
fn mounted_missing_client_and_server_failure_remain_visible() {
    let _guard = SessionGuard::new();
    crate::i18n::init(Some("en"));
    for missing_client in [true, false] {
        let text = mount_panel(move |panel| {
            paused_runtime().block_on(async {
                let (client, server) = controlled_client();
                let operation = PluginOperation::installed("enable", &plugin("user")).expect("mounted missing client and server failure remain visible: the installed fixture operation uses valid inputs");
                let ticket = panel
                    .operation
                    .write()
                    .begin(operation.clone(), super::super::current_scope());
                let state = panel.operation;
                let task = super::launch(
                    ticket,
                    operation,
                    (!missing_client).then_some(client),
                    move |ticket, outcome| {
                        state.write().complete(ticket, outcome);
                        None
                    },
                );
                if !missing_client {
                    let id = mutation_request(&server, "plugin/toggle").await;
                    server
                        .send_response(id, Err(AcpError::new(-32603, "settings permission denied")))
                        .await
                        .expect("mounted missing client and server failure remain visible: fixture task and request must complete successfully");
                }
                task.await.expect("mounted missing client and server failure remain visible: fixture task and request must complete successfully");
                assert!(panel.operation.read().pending_action().is_none());
            });
        });
        assert!(text.contains(if missing_client {
            "ACP client not available"
        } else {
            "settings permission denied"
        }));
    }
}

#[test]
#[serial]
fn mounted_unmanaged_or_ambiguous_mutations_report_reason_without_pending() {
    let _guard = SessionGuard::new();
    crate::i18n::init(Some("en"));
    for (scope, capability, management_error) in [
        (None, Some(false), Some("Plugin source is not managed")),
        (
            None,
            Some(true),
            Some("Plugin installation scope is ambiguous"),
        ),
        (
            Some("session"),
            Some(true),
            Some("Plugin installation scope is ambiguous"),
        ),
        (
            Some("user"),
            Some(false),
            Some("Plugin source is not managed"),
        ),
        (Some("project"), None, None),
        (None, Some(false), None),
        (None, Some(false), Some(" ")),
    ] {
        let mut summary = plugin("user");
        summary.install_scope = scope.map(str::to_string);
        summary.toggle_supported = capability;
        summary.management_error = management_error.map(str::to_string);
        let expected = management_error
            .filter(|error| !error.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| crate::i18n::tr("panel-plugin-management-unsupported"));
        for action in ["enable", "disable", "uninstall", "update"] {
            let summary = summary.clone();
            let expected = expected.clone();
            mount_panel(move |panel| {
                paused_runtime().block_on(async {
                    let (_client, server) = controlled_client();
                    let identity = super::super::InstalledIdentity::new(
                        &summary,
                        super::super::current_scope(),
                    );
                    *panel.detail_plugin.write() = Some(identity.clone());
                    super::installed_action(
                        action,
                        &summary,
                        panel.operation,
                        panel.confirm_action,
                        panel.detail_plugin,
                    );
                    assert_eq!(
                        panel.operation.read().error.as_deref(),
                        Some(expected.as_str())
                    );
                    assert!(panel.operation.read().pending_action().is_none());
                    assert!(panel.operation.read().confirmation.is_none());
                    assert_eq!(*panel.detail_plugin.read(), Some(identity));
                    assert!(
                        tokio::time::timeout(Duration::from_millis(1), server.recv())
                            .await
                            .is_err()
                    );
                });
            });
        }
    }
}

/// 回归（同类缺陷）：弹窗占用前景时，Discover 搜索框的 High handler 必须整体让路。
/// 它与弹窗同为 `EventPriority::High` 且注册先于 `PopupOverlay`，抢键会让
/// HITL/OAuth 等弹窗收不到输入。
#[test]
#[serial]
fn popup_owns_keyboard_over_discover_search() {
    use crate::kit::atoms::{ACTIVE_PANEL, POPUP_KIND, PluginViewTab, PopupKind};

    struct PopupGuard(Option<PopupKind>);
    impl Drop for PopupGuard {
        fn drop(&mut self) {
            *POPUP_KIND.state().write() = self.0;
        }
    }
    let _popup_guard = PopupGuard(*POPUP_KIND.state().read());
    *POPUP_KIND.state().write() = Some(PopupKind::Hitl);

    mount_panel(|panel| {
        *panel.active_tab.write() = PluginViewTab::Discover;
        let panel_before = ACTIVE_PANEL.get();
        for code in [
            KeyCode::Char('a'),
            KeyCode::Backspace,
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Down,
        ] {
            assert_eq!(
                panel.search_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))),
                ratatui_kit::EventResult::Ignored,
                "{code:?} 必须留给弹窗"
            );
        }
        assert!(
            panel.discover.read().editor.text.is_empty(),
            "字符不得进入搜索框"
        );
        assert_eq!(ACTIVE_PANEL.get(), panel_before, "Esc 不得关面板");
    });
}

use crate::kit::atoms::ACTIVE_SESSION_ID;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

/// footer 只合并「会话不可用」与本来源（plugin/list）的失败：其它来源的错误不在此显示。
#[test]
#[serial_test::serial]
fn footer_shows_own_source_error_and_session_error_only() {
    use crate::kit::atoms::MCP_PROJECTION_ERROR;
    use crate::kit::atoms::PLUGIN_PROJECTION_ERROR;
    use crate::kit::atoms::SERVICE_PROJECTION_ERROR;

    let previous_session = SERVICE_PROJECTION_ERROR.state().read().clone();
    let previous_plugin = PLUGIN_PROJECTION_ERROR.state().read().clone();
    let previous_mcp = MCP_PROJECTION_ERROR.state().read().clone();
    SERVICE_PROJECTION_ERROR.set(None);
    PLUGIN_PROJECTION_ERROR.set(Some("plugin/list: boom".into()));
    MCP_PROJECTION_ERROR.set(Some("mcp/list: other-source".into()));

    let text = mount_panel_frames(2, |_| {});
    assert!(
        text.contains("plugin/list: boom"),
        "本来源失败必须可见：{text}"
    );
    assert!(
        !text.contains("mcp/list: other-source"),
        "其它来源失败不得显示在插件面板：{text}"
    );

    SERVICE_PROJECTION_ERROR.set(Some("session switching".into()));
    let text = mount_panel_frames(2, |_| {});
    assert!(text.contains("session switching"), "{text}");

    SERVICE_PROJECTION_ERROR.set(previous_session);
    PLUGIN_PROJECTION_ERROR.set(previous_plugin);
    MCP_PROJECTION_ERROR.set(previous_mcp);
}
