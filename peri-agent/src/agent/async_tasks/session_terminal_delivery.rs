use std::sync::Arc;

use peri_acp_types::session::{MessageKind, MessageSource, QueuedMessage};
use peri_acp_types::system_reminder::TrustedSystemReminder;
use peri_acp_types::tasks::TaskTerminalDelivery;
use sha2::{Digest, Sha256};

use crate::session::MessageQueue;

pub(crate) fn terminal_delivery_id(
    task_id: &str,
    terminal_transition_id: &str,
) -> peri_acp_types::messages::MessageId {
    let mut hasher = Sha256::new();
    hasher.update((task_id.len() as u64).to_be_bytes());
    hasher.update(task_id.as_bytes());
    hasher.update((terminal_transition_id.len() as u64).to_be_bytes());
    hasher.update(terminal_transition_id.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    peri_acp_types::messages::MessageId::from(uuid::Uuid::from_bytes(bytes))
}

pub(crate) struct SessionTerminalDelivery {
    queue: MessageQueue,
}

impl SessionTerminalDelivery {
    pub(crate) fn for_queue(queue: MessageQueue) -> Arc<dyn TaskTerminalDelivery> {
        Arc::new(Self { queue })
    }
}

pub(crate) fn block_on_delivery(
    future: impl std::future::Future<Output = Result<(), String>> + Send,
) -> Result<(), String> {
    // 调用方可能是 runtime 线程（shell 监视线程不会），也可能完全没有 runtime
    // （同步测试）。统一在独立线程的新 runtime 上等待真实提交：既不依赖调用
    // 线程模型，也不允许先返回成功再 detached 写入。
    //
    // 这是同步能力面，等待期间占住调用线程。异步 owner 必须在阻塞池执行
    // （`TaskManager::settle_completed_awaited`），或直接 await `deliver`；
    // 不能在 Tokio worker 上调用本方法等待存储。
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let bridge = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| format!("terminal delivery bridge runtime: {error}"))?;
                bridge.block_on(future)
            })
            .join()
            .map_err(|_| "terminal delivery bridge thread panicked".to_string())?
    })
}

impl TaskTerminalDelivery for SessionTerminalDelivery {
    fn accept(
        &self,
        delivery_id: peri_acp_types::messages::MessageId,
        reminder: &TrustedSystemReminder,
        source: MessageSource,
    ) -> Result<(), String> {
        let future = self.deliver(delivery_id, reminder, source);
        block_on_delivery(future)
    }

    fn deliver<'a>(
        &'a self,
        delivery_id: peri_acp_types::messages::MessageId,
        reminder: &'a TrustedSystemReminder,
        source: MessageSource,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            use peri_acp_types::session_resources::{
                SessionResourceError, SessionResourceErrorKind,
            };
            use peri_acp_types::tasks::BgTaskKind;
            // A committed reminder retains the producer identity even after
            // its MQ envelope is gone. An old route cannot substitute a sender.
            if [
                BgTaskKind::Shell,
                BgTaskKind::Agent,
                BgTaskKind::Workflow,
                BgTaskKind::Mcp,
            ]
            .iter()
            .any(|kind| {
                kind.reminder_source() == reminder.as_reminder().source.0
                    && kind.completion_source() != source
            }) {
                return Err("conflicting terminal result identity: producer mismatch".into());
            }
            // Durable admission is the sole delivery acknowledgement. Reuse the
            // same ID on a lost acknowledgement; never re-execute the task.
            self.queue
                .enqueue(QueuedMessage::system_reminder_with_delivery_id(
                    MessageKind::Defer,
                    source,
                    reminder.clone(),
                    delivery_id,
                ))
                .await
                .map(|_| ())
                .map_err(|error| {
                    if matches!(
                        error
                            .downcast_ref::<SessionResourceError>()
                            .map(SessionResourceError::kind),
                        Some(SessionResourceErrorKind::Conflict { .. })
                    ) {
                        format!("conflicting terminal result identity: {error}")
                    } else {
                        error.to_string()
                    }
                })
        })
    }
}

#[cfg(test)]
#[path = "delivery_test.rs"]
mod tests;
