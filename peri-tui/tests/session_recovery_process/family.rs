//! H07.5.6：真实 Agent fork 与同一输入的三条执行轨迹。只通过 ACP 和模型端点驱动，
//! 进程之外用只读会话接口观察提交边界，不向库中注入任何状态。
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::time::Duration;

use peri_acp_types::messages::BaseMessage;
use peri_acp_types::session::{MessageSource, MqEntry, MqFilter};
use peri_acp_types::session_resources::{AccessMode, SessionResources};
use peri_acp_types::session_store::SessionStoreDeployment;
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::thread::{AgentStatus, ThreadId, WorkState, completion_target};
use peri_tui::acp_client::interaction_response::{
    permission_selected_allow_once_response, permission_tool_call,
};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::{
    AcpProcess, QUIET_WINDOW, RECOVERY_BODY, TURN_TIMEOUT, read_session_request, respond_block,
    respond_text, stderr_tail, write_settings,
};

const PROMPT: &str = "H075-original-input-74e6";
const TASK: &str = "H075-family-read-code";
const SPAWN: &str = "spawn-family";
const OUTPUT: &str = "child-code-73491";

#[derive(Clone, Copy, PartialEq)]
enum Cuts {
    None,
    Running,
    RunningQueuedReceived,
}

struct Call {
    owner: ThreadId,
    messages: String,
    socket: TcpStream,
}

async fn provider(listener: TcpListener, tx: mpsc::UnboundedSender<Call>) {
    loop {
        let (mut socket, _) = listener.accept().await.expect("本地模型端点接收请求");
        let (owner, body) = read_session_request(&mut socket).await;
        if body.to_string().contains("<session_title_directive>") {
            respond_text(&mut socket, "").await;
            continue;
        }
        let call = Call {
            owner: owner.expect("每个模型请求应带 x-session-id"),
            messages: body["messages"].to_string(),
            socket,
        };
        if tx.send(call).is_err() {
            break;
        }
    }
}

struct Host {
    child: Child,
    stdin: ChildStdin,
}

impl Host {
    fn running(acp: AcpProcess) -> Self {
        // 余下的驱动只走模型端点。排空通知，避免重放历史填满 stdout 管道。
        let mut lines = acp.lines;
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        Self {
            child: acp.child,
            stdin: acp.stdin,
        }
    }

    async fn restart(mut self, root: &Path, sid: &ThreadId) -> Self {
        self.child.start_kill().expect("发出 SIGKILL");
        let status = self.child.wait().await.expect("回收中断进程");
        assert_eq!(status.signal(), Some(9));
        let mut resumed = AcpProcess::spawn(root, &root.join("threads.db"), &root.join("host.log"));
        resumed.initialize().await;
        let id = resumed
            .request(
                "session/resume",
                json!({
                    "cwd": root, "sessionId": sid, "replayFrom": {"type": "start"}
                }),
            )
            .await;
        resumed.response(id).await.expect("冷启动仅恢复根会话");
        Self::running(resumed)
    }

    async fn finish(mut self) {
        drop(self.stdin);
        assert!(self.child.wait().await.expect("回收完成的进程").success());
    }
}

async fn next(rx: &mut mpsc::UnboundedReceiver<Call>) -> Call {
    rx.recv().await.expect("模型端点意外关闭")
}

async fn launch(rx: &mut mpsc::UnboundedReceiver<Call>, sid: &ThreadId) {
    let mut first = next(rx).await;
    assert_eq!(&first.owner, sid);
    assert!(first.messages.contains(PROMPT) && !first.messages.contains(OUTPUT));
    let args = json!({"fork": true, "prompt": TASK});
    respond_block(
        &mut first.socket,
        json!({"type":"tool_use","id":SPAWN,"name":"Agent","input":{}}),
        json!({"type":"input_json_delta","partial_json":args.to_string()}),
        "tool_use",
    )
    .await;
}

// 仅同意根会话对本次指定参数的这一个 Agent 请求，沿用 TUI 的 v2 解析与应答。
async fn approve_fork(acp: &mut AcpProcess, sid: &ThreadId) {
    loop {
        let line = acp
            .lines
            .next_line()
            .await
            .expect("读取 ACP")
            .expect("等待 Agent 审批");
        let packet: Value = serde_json::from_str(&line).expect("ACP JSON");
        if packet["method"] != "session/request_permission" {
            continue;
        }
        let params = &packet["params"];
        assert_eq!(params["sessionId"].as_str(), Some(sid.as_str()));
        let call = permission_tool_call(params).expect("工具审批");
        assert_eq!(call["toolCallId"], SPAWN);
        assert_eq!(call["name"], "Agent");
        assert_eq!(call["rawInput"], json!({"fork":true, "prompt":TASK}));
        let response = json!({
            "jsonrpc":"2.0", "id":packet["id"], "result":permission_selected_allow_once_response()
        });
        acp.stdin
            .write_all(format!("{response}\n").as_bytes())
            .await
            .expect("单次批准");
        acp.stdin.flush().await.expect("发送审批结果");
        break;
    }
}

async fn pair(
    rx: &mut mpsc::UnboundedReceiver<Call>,
    sid: &ThreadId,
    recovered: bool,
) -> (Call, Call) {
    let (mut parent, mut worker) = (next(rx).await, next(rx).await);
    if &parent.owner != sid {
        std::mem::swap(&mut parent, &mut worker);
    }
    assert_eq!(&parent.owner, sid);
    assert_ne!(&worker.owner, sid);
    assert!(parent.messages.contains(PROMPT) && !parent.messages.contains(OUTPUT));
    assert!(worker.messages.contains(TASK) && !worker.messages.contains(OUTPUT));
    for request in [&parent, &worker] {
        assert_eq!(request.messages.contains(RECOVERY_BODY), recovered);
    }
    (parent, worker)
}

async fn check_family(
    db: &dyn SessionResources,
    sid: &ThreadId,
    child: &ThreadId,
    parent_work: WorkState,
    child_status: AgentStatus,
) {
    let p = db.load_session_meta(sid).await.expect("父会话存在");
    assert_eq!(
        (p.agent_status, p.work_state),
        (AgentStatus::Active, parent_work)
    );
    let children = db.list_children(sid).await.expect("读取直接子会话");
    assert_eq!(children.len(), 1, "恢复不应重复 fork");
    let c = &children[0];
    assert_eq!(&c.id, child);
    assert_eq!(c.parent_thread_id.as_ref(), Some(sid));
    assert_eq!(
        &completion_target(c.config.as_deref()).expect("持久化收件人"),
        sid
    );
    let work = if child_status == AgentStatus::Done {
        WorkState::Idle
    } else {
        WorkState::Working
    };
    assert_eq!((c.agent_status, c.work_state), (child_status, work));
}

async fn wait_idle(db: &dyn SessionResources, id: &ThreadId, status: AgentStatus) {
    loop {
        let meta = db.load_session_meta(id).await.expect("读取工作状态");
        if meta.work_state == WorkState::Idle && meta.agent_status == status {
            break;
        }
        peri_time::sleep(Duration::from_millis(20)).await;
    }
}

async fn check_delivery(
    db: &dyn SessionResources,
    sid: &ThreadId,
    queued: &MqEntry,
) -> Vec<BaseMessage> {
    assert_eq!(db.mq_count(sid).await.expect("父收件箱"), 0);
    let history = db.load_session_history(sid).await.expect("父历史");
    let mut results = Vec::new();
    let mut messages = Vec::new();
    for row in history {
        match row {
            PersistedPayload::Message(msg) => messages.push(msg),
            PersistedPayload::SystemReminder { id, reminder }
                if reminder.as_reminder().source.0 == "subagent" =>
            {
                results.push((id, reminder));
            }
            _ => {}
        }
    }
    let PersistedPayload::SystemReminder { reminder, .. } = &queued.payload else {
        panic!("子结果必须是系统提醒");
    };
    assert_eq!(results, [(queued.id, reminder.clone())]);
    messages
}

async fn run(root: &Path, cuts: Cuts) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("绑定本地测试端点");
    write_settings(root, listener.local_addr().expect("测试端点地址"));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let served = tokio::spawn(provider(listener, tx));
    let db_path = root.join("threads.db");
    let mut acp = AcpProcess::spawn(root, &db_path, &root.join("host.log"));
    acp.initialize().await;
    let id = acp.request("session/new", json!({"cwd":root})).await;
    let sid = acp.response(id).await.expect("创建会话")["sessionId"]
        .as_str()
        .expect("父 ID")
        .to_owned();
    let id = acp
        .request(
            "session/prompt",
            json!({
                "sessionId":sid, "prompt":[{"type":"text","text":PROMPT}]
            }),
        )
        .await;
    acp.response(id).await.expect("接纳唯一用户输入");
    tokio::join!(launch(&mut rx, &sid), approve_fork(&mut acp, &sid));
    let mut host = Host::running(acp);
    let deployment = SessionStoreDeployment::local_path(db_path).with_access(AccessMode::ReadOnly);
    let store = peri_resources::Resources::open_deployment(&deployment)
        .await
        .expect("只读观察会话")
        .into_session_resources();
    let db = store.as_ref();

    let (mut parent, mut worker) = pair(&mut rx, &sid, false).await;
    let child = worker.owner.clone();
    check_family(db, &sid, &child, WorkState::Working, AgentStatus::Active).await;

    if cuts != Cuts::None {
        // 第一刀：两个模型请求均已到达，均未回复。
        host = host.restart(root, &sid).await;
        (parent, worker) = pair(&mut rx, &sid, true).await;
        assert_eq!(worker.owner, child);
        check_family(db, &sid, &child, WorkState::Working, AgentStatus::Active).await;
    }
    respond_text(&mut worker.socket, OUTPUT).await;
    wait_idle(db, &child, AgentStatus::Done).await;
    check_family(db, &sid, &child, WorkState::Working, AgentStatus::Done).await;
    let pending = db
        .mq_query(&sid, MqFilter::default())
        .await
        .expect("父 MQ 快照");
    assert_eq!(pending.len(), 1);
    let queued = &pending[0];
    assert_eq!(queued.source, MessageSource::SubAgentComplete);
    let PersistedPayload::SystemReminder { id, reminder } = &queued.payload else {
        panic!("父 MQ 应保存子结果提醒");
    };
    assert_eq!(*id, queued.id);
    let result = reminder.as_reminder();
    assert_eq!(result.source.0, "subagent");
    assert_eq!(result.kind, "completed");
    assert_eq!(result.metadata["child_thread_id"], child);
    assert!(result.body.contains(&format!("child_thread_id: {child}")));

    if cuts == Cuts::RunningQueuedReceived {
        // 第二刀：子已提交，结果仍在父 MQ，父的模型请求尚未返回。
        host = host.restart(root, &sid).await;
    } else {
        respond_text(&mut parent.socket, "continue").await;
    }
    let repeat = cuts == Cuts::RunningQueuedReceived;
    let mut occurrences = Vec::new();
    for attempt in 0..=usize::from(repeat) {
        let mut request = next(&mut rx).await;
        assert_eq!(request.owner, sid);
        check_delivery(db, &sid, queued).await;
        let input = request.messages;
        assert!(input.contains(PROMPT));
        assert_eq!(input.matches("后台任务结果").count(), 1);
        let quoted = json!(result.body).to_string();
        assert!(
            input.contains(&quoted[1..quoted.len() - 1]),
            "父模型未收到完整的入队正文"
        );
        occurrences.push(input.matches(OUTPUT).count());
        if repeat && attempt == 0 {
            // 第三刀：父已消费提醒并请求模型，但尚未得到终答。
            host = host.restart(root, &sid).await;
            continue;
        }
        // 即使正文缺失也走完进程，捕获父实际落库的错误终答。
        let answer = match input.split_once("child-code-") {
            Some((_, suffix)) => {
                let digits: String = suffix.chars().take_while(char::is_ascii_digit).collect();
                format!("parent-read-{digits}")
            }
            None => "parent-result-unavailable".to_owned(),
        };
        respond_text(&mut request.socket, &answer).await;
    }
    wait_idle(db, &sid, AgentStatus::Active).await;
    assert!(
        timeout(QUIET_WINDOW, rx.recv()).await.is_err(),
        "不得出现额外模型请求"
    );
    host.finish().await;
    check_family(db, &sid, &child, WorkState::Idle, AgentStatus::Done).await;
    let messages = check_delivery(db, &sid, queued).await;
    assert_eq!(
        messages
            .iter()
            .filter(|m| matches!(m, BaseMessage::Human { .. }) && m.content().contains(PROMPT))
            .count(),
        1
    );
    assert_eq!(
        messages
            .iter()
            .flat_map(BaseMessage::tool_calls)
            .filter(|c| c.id == SPAWN)
            .count(),
        1
    );
    let tool_replies = messages.iter().filter(|m| {
        matches!(m, BaseMessage::Tool { tool_call_id, is_error: false, .. } if tool_call_id == SPAWN)
    });
    assert_eq!(tool_replies.count(), 1);
    let replies: Vec<_> = messages
        .iter()
        .filter(|m| matches!(m, BaseMessage::Ai { .. }) && !m.has_tool_calls())
        .map(BaseMessage::content)
        .collect();
    let expected = if repeat {
        vec!["parent-read-73491"]
    } else {
        vec!["continue", "parent-read-73491"]
    };

    let child_history = db.load_session_history(&child).await.expect("子历史");
    let outputs: Vec<_> = child_history
        .iter()
        .filter_map(PersistedPayload::as_message)
        .filter(|m| matches!(m, BaseMessage::Ai { .. }) && !m.has_tool_calls())
        .map(BaseMessage::content)
        .collect();
    assert_eq!(outputs, [OUTPUT]);
    served.abort();
    assert_eq!(
        occurrences,
        vec![1; 1 + usize::from(repeat)],
        "每次父模型请求应有一份子正文；实际终答 {replies:?}；入队正文 {}",
        result.body
    );
    assert_eq!(replies, expected);
}

async fn exercise(cuts: Cuts) {
    let sandbox = tempfile::tempdir().expect("独立测试目录");
    let root = sandbox.path().canonicalize().expect("绝对路径");
    if timeout(TURN_TIMEOUT, run(&root, cuts)).await.is_err() {
        panic!("父子运行超时\n{}", stderr_tail(&root.join("host.log")));
    }
}

#[tokio::test]
async fn live_child_result_reaches_parent() {
    exercise(Cuts::None).await;
}

#[tokio::test]
async fn recovered_child_result_reaches_parent() {
    exercise(Cuts::Running).await;
}

#[tokio::test]
async fn child_result_survives_restarts_before_and_after_handoff() {
    exercise(Cuts::RunningQueuedReceived).await;
}
