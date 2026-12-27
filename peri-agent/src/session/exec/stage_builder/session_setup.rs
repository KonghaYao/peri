//! 主 Session 的冻结数据、持久化与 async owner 装配。
use crate::session::exec::executor::FrozenSessionData;
use crate::session::exec::stage_builder::StageBuildInput;
use crate::session::Session;
use peri_acp_types::cron::CronSchedulerPort;
use peri_acp_types::session::CronOwner;
use peri_acp_types::session::MessageQueue;
use peri_acp_types::session::SessionInbox;
use std::sync::Arc;

pub(super) fn build_session(
    input: &StageBuildInput,
    frozen_session: &FrozenSessionData,
    cwd: &str,
    session_id: &str,
    cancel_arc: &Arc<tokio_util::sync::CancellationToken>,
    shared_queue: &MessageQueue,
    cron_scheduler: Option<&Arc<dyn CronSchedulerPort>>,
) -> Arc<Session> {
    // 构造 v2 Session（复用外部 cancel token + 会话级共享 MessageQueue）
    let cwd_arc: Arc<str> = Arc::from(cwd);
    let frozen_ctx = frozen_session.v2_frozen().clone();
    let session = Session::new_with_cancel_and_queue(
        cwd_arc,
        frozen_ctx,
        None,
        cancel_arc.clone(),
        shared_queue.clone(),
    );

    session.set_compact_exposure(Arc::clone(&input.compact_exposure));
    session.set_pending_compact(input.pending_compact.clone().unwrap_or_default());

    // 会话级结果处理责任 owner：宿主注入的实例跨 prompt 复用；无宿主时建立
    // 本地 owner（与本次执行的 delivery 共用同一实例）。
    let async_result_mailbox = input.async_result_mailbox.clone().unwrap_or_else(|| {
        Arc::new(
            crate::session::async_result_mailbox::AsyncResultMailbox::new(
                session_id,
                input.thread_id.clone().unwrap_or_default(),
            ),
        )
    });
    session.set_async_result_mailbox(async_result_mailbox);

    // 激活 transcript persistence（compact flags 跨 prompt 持久化）
    if let (Some(store), Some(tid)) = (input.session_resources.as_ref(), input.thread_id.as_ref()) {
        let transcript_arc = session.transcript();
        let mut transcript = transcript_arc.write();
        let old = std::mem::take(&mut *transcript);
        *transcript = old.with_persistence(store.clone(), tid.clone());
    }

    // Async Owners（SessionInbox + CronOwner）
    //
    // Session 级路径（TUI/stdio 交互，存在 SessionManager）：cron bridge 由
    // SessionManager::cron_bridge_for 在 AcpSession 上懒启动，跨 turn 存活——
    // turn 结束（含 retry Error）不会关闭 bridge。
    // 此处不再挂载 turn 级 CronOwner，也不调用 set_async_owners
    // （AsyncOwners 容器无生产消费者；executor 的 idle_inbox 走 session 级 inbox）。
    //
    // 无 SessionManager 的路径（print 模式 -p，单次进程）：保留原 turn 级挂载，
    // 行为与现状完全一致。
    if input.launch_cron_bridge.is_some() {
        if let Some(ref launch) = input.launch_cron_bridge {
            launch(session_id);
        }
    } else if cron_scheduler.is_some() {
        if let Some(pool) = input.mcp_pool.clone() {
            let session_inbox = SessionInbox::new(Arc::new(shared_queue.clone()));
            let inbox_handle = session_inbox.handle();
            let (prompt_tx, prompt_rx) = tokio::sync::mpsc::unbounded_channel();
            crate::session::cron_events::forward_cron_triggers(
                pool,
                cancel_arc.as_ref().clone(),
                move |trigger| prompt_tx.send(trigger.prompt).is_ok(),
            );
            let mut owner = CronOwner::new();
            owner.start(prompt_rx, inbox_handle, cancel_arc.clone());
            session.set_async_owners(session_inbox, Some(owner));
        }
    }

    // MCP 订阅 inbox 惰性注册（幂等；SessionManager 路径注册到订阅端口，
    // 无 SessionManager 时 no-op——print 模式不接收外部订阅通知唤醒）
    if let Some(ref launch) = input.launch_mcp_subscription {
        launch(session_id);
    }

    session
}
