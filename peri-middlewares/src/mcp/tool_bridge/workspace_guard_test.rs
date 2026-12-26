use super::*;
use peri_acp_types::{
    builtin_mcp::BUILTIN_V5_SERVER_NAME,
    workspace_execution::{BashRequest, BashTransport, ExecStream, WorkspaceRuntime},
};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct Remote;

#[async_trait::async_trait]
impl BashTransport for Remote {
    async fn exec(&self, _: BashRequest, _: CancellationToken) -> Result<ExecStream> {
        panic!("no transport should run during admission")
    }
}

#[test]
fn a_local_script_or_journal_cannot_execute_on_a_different_target() {
    let slot = WorkspaceSlot::new(WorkspaceRuntime::default(), vec![]);
    let replay = json!({"resumeFromRunId":"previous", "script":"new"});
    let start = json!({"scriptPath":"old.js"});
    for source in ["workflow", BUILTIN_V5_SERVER_NAME] {
        let mut current = slot.try_switch(0).unwrap();
        current.transport = Some(Arc::new(Remote));
        drop(current);
        for args in [&start, &replay] {
            assert!(admit(Some(slot.clone()), Some(source), "Workflow", args).is_err());
        }
        // A user MCP with a similarly named tool isn't a builtin workflow.
        assert!(admit(Some(slot.clone()), None, "Workflow", &start).is_ok());
        assert!(admit(
            Some(slot.clone()),
            Some(source),
            "WorkflowStatus",
            &json!({})
        )
        .is_ok());
        let mut current = slot.try_switch(0).unwrap();
        current.transport = None;
        current.epoch = 2;
        drop(current);
        assert!(admit(Some(slot.clone()), Some(source), "Workflow", &replay).is_err());
        assert!(admit(Some(slot.clone()), Some(source), "Workflow", &start).is_ok());
        slot.try_switch(2).unwrap().epoch = 0;
        assert!(admit(Some(slot.clone()), Some(source), "Workflow", &replay).is_ok());
    }
}

#[test]
fn a_pending_call_and_workspace_switch_exclude_each_other() {
    let slot = WorkspaceSlot::new(WorkspaceRuntime::default(), vec![]);
    let lease = admit(
        Some(slot.clone()),
        Some(BUILTIN_V5_SERVER_NAME),
        "Read",
        &json!({}),
    )
    .unwrap();
    assert!(slot.try_switch(0).is_err());
    drop(lease);
    let _switch = slot.try_switch(0).unwrap();
    assert!(admit(Some(slot.clone()), None, "external", &json!({})).is_err());
}
