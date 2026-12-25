//! Launch once, then transfer the same pinned future to the session task
//! manager on foreground timeout. Never manufacture a host PID.
use super::{complete, invalid, CallToolResponse, McpError, WorkspaceLease};
use crate::shell_tasks::ShellTasks;
use futures::StreamExt;
use peri_acp_types::{
    event::BackgroundTaskResult,
    tasks::{BgTaskKind, BgTaskRegistration},
    tools::{ToolExecutionEvidence, ToolExecutionStatus},
    workspace_execution::{BashRequest, ExecEvent},
};
use peri_agent::agent::async_tasks;
use peri_mcp_common::{result_mapping::with_execution, workspace::ExecutionGuard};
use rmcp::model::CreateTaskResult;
use serde_json::Value;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const PREVIEW: usize = 128 * 1024;
struct Output {
    text: String,
    exit: Option<i32>,
    truncated: bool,
}

async fn run(lease: WorkspaceLease, request: BashRequest, cancel: CancellationToken) -> Output {
    let mut guard = ExecutionGuard::new(&lease);
    let _cancel_on_drop = cancel.clone().drop_guard();
    let mut stdout = Vec::<u8>::new();
    let mut stderr = Vec::<u8>::new();
    let mut truncated = false;
    let pump = async {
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
            let (buf, bytes) = match event.ok()? {
                ExecEvent::Stdout(data) => (&mut stdout, data),
                ExecEvent::Stderr(data) => (&mut stderr, data),
                ExecEvent::Exit(n) => {
                    code = Some(n);
                    continue;
                }
            };
            let n = PREVIEW.saturating_sub(buf.len()).min(bytes.len());
            truncated |= n < bytes.len();
            buf.extend_from_slice(&bytes[..n]);
        }
        code
    };
    let exit = tokio::select! {
        result=pump=>result,
        _=cancel.cancelled()=>None,
    };
    let mut text = crate::terminal::merge_output(
        &String::from_utf8_lossy(&stdout),
        &String::from_utf8_lossy(&stderr),
        exit,
    );
    if truncated {
        text.push_str("\n[Output truncated on remote workspace]");
    }
    if exit.is_some() {
        guard.finished();
    } else {
        text.push_str("\n[Remote command outcome unknown. Do not retry without verification.]");
    }
    Output {
        text,
        exit,
        truncated,
    }
}

pub(super) async fn execute(
    view: WorkspaceLease,
    input: Value,
    request_cancel: CancellationToken,
    tasks: Option<&ShellTasks>,
    supports_tasks: bool,
    owner: Option<&str>,
    thread_owner: Option<&str>,
) -> Result<CallToolResponse, McpError> {
    let script = input["command"]
        .as_str()
        .ok_or_else(|| invalid("missing Bash command"))?
        .to_owned();
    let background = input["run_in_background"].as_bool().unwrap_or(false);
    let summary = script.chars().take(80).collect::<String>();
    let timeout = if background {
        async_tasks::parse_background_timeout(&input)
            .map_err(invalid)?
            .map(Duration::from_millis)
    } else {
        None
    };
    let request = BashRequest {
        script,
        cwd: input["cwd"].as_str().map(str::to_owned),
        timeout,
    };
    let cancel = CancellationToken::new();
    let started = peri_time::monotonic_now();
    let mut execution = Box::pin(run(view.clone(), request, cancel.clone()));
    if !background {
        let budget = Duration::from_millis(
            async_tasks::parse_foreground_timeout(&input)
                .map_err(invalid)?
                .0,
        );
        tokio::select! {
            biased;
            _ = request_cancel.cancelled()=>return Err(invalid("command cancelled; remote outcome unknown")),
            output=&mut execution=>{
                let status=match output.exit {
                    Some(0)=>ToolExecutionStatus::Completed,
                    Some(_)=>ToolExecutionStatus::Failed,
                    None=>ToolExecutionStatus::Unknown,
                };
                let evidence=ToolExecutionEvidence{status,task_id:None,exit_code:output.exit,output_ref:None,output_truncated:output.truncated};
                return Ok(CallToolResponse::Complete(with_execution(complete(output.text,output.exit==Some(0)),Some(&evidence))));
            },
            _ = tokio::time::sleep(budget)=>{},
        }
    }
    let tasks = tasks.ok_or_else(|| invalid("remote background execution unavailable"))?;
    let manager = tasks.manager();
    let id = async_tasks::bg_shell_task_id();
    let ticket = manager
        .register(BgTaskRegistration {
            task_id: id.clone(),
            kind: BgTaskKind::Shell,
            summary: summary.clone(),
            pid: None,
            kill: Some(Box::new(move || cancel.cancel())),
        })
        .map_err(invalid)?;
    let delivery = tasks
        .completion_callback_for_scope(owner.map(str::to_owned), thread_owner.map(str::to_owned));
    let worker = manager.clone();
    let task_id = id.clone();
    let on_failure = ticket.clone();
    manager
        .spawn_owned(Box::pin(async move {
            let result = execution.await;
            let outcome = BackgroundTaskResult {
                task_id,
                agent_name: "bg-shell".into(),
                prompt_summary: summary,
                success: result.exit == Some(0),
                output: result.text,
                tool_calls_count: 0,
                duration_ms: started.elapsed().as_millis() as u64,
                timed_out: false,
                child_thread_id: None,
                subagent_failure: None,
                shell_output: None,
            };
            if let Err(error) = worker.settle_completed(&ticket, outcome, delivery) {
                tracing::warn!(%error,"remote shell completion delivery failed");
            }
            drop(view);
        }))
        .map_err(|error| {
            let _ = manager.cancel(on_failure.task_id());
            invalid(error)
        })?;
    let task = tasks.track_promoted_scoped(&id, owner, thread_owner);
    if supports_tasks {
        return Ok(CallToolResponse::Task(CreateTaskResult::new(task)));
    }
    let evidence = ToolExecutionEvidence {
        status: if background {
            ToolExecutionStatus::Running
        } else {
            ToolExecutionStatus::RunningAfterTimeout
        },
        task_id: Some(id.clone()),
        exit_code: None,
        output_ref: None,
        output_truncated: false,
    };
    Ok(CallToolResponse::Complete(with_execution(
        complete(
            format!("Background shell task started.\ntask_id: {id}"),
            true,
        ),
        Some(&evidence),
    )))
}
