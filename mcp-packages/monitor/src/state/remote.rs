//! Feed the same bounded line parser as local monitors without spawning a
//! host shell or interpreting a remote PID as a local process group.
use super::{capture_lines, MonitorStatus, MonitorTask};
use futures::StreamExt;
use peri_acp_types::workspace_execution::{BashRequest, ExecEvent, WorkspaceLease};
use peri_mcp_common::workspace::ExecutionGuard;
use std::sync::Arc;
use tokio::io::{AsyncWriteExt, BufReader};

pub(super) async fn run(
    task: Arc<MonitorTask>,
    lease: WorkspaceLease,
    script: String,
    cwd: Option<String>,
) {
    let mut guard = ExecutionGuard::new(&lease);
    let (mut out, reader) = tokio::io::duplex(65536);
    let (mut err, error_reader) = tokio::io::duplex(65536);
    let request = BashRequest {
        script,
        cwd,
        timeout: Some(task.deadline),
    };
    let cancel = task.cancel.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let pump = async move {
        let mut stream = lease
            .transport
            .as_ref()?
            .exec(request, cancel.clone())
            .await
            .ok()?;
        let mut code = None;
        while let Some(event) = stream.next().await {
            if code.is_some() {
                return None;
            }
            match event.ok()? {
                ExecEvent::Stdout(bytes) => out.write_all(&bytes).await.ok()?,
                ExecEvent::Stderr(bytes) => err.write_all(&bytes).await.ok()?,
                ExecEvent::Exit(status) => code = Some(status),
            }
        }
        code
    };
    let collect = async {
        tokio::select! {
            exit = pump => exit,
            _ = task.cancel.cancelled() => None,
            _ = tokio::time::sleep(task.deadline) => None,
        }
    };
    let (exit, (), ()) = tokio::join!(
        collect,
        capture_lines(BufReader::new(reader), "stdout", task.clone()),
        capture_lines(BufReader::new(error_reader), "stderr", task.clone()),
    );
    if let Some(code) = exit {
        guard.finished();
        let status = if code == 0 {
            MonitorStatus::Completed
        } else {
            MonitorStatus::Failed
        };
        task.finalize(
            status,
            format!("Remote command exited with status {code}."),
            false,
        );
    } else {
        task.finalize(MonitorStatus::Failed, "Remote monitor stopped receiving events. Command outcome and process cleanup are unknown.".into(), false);
    }
}
