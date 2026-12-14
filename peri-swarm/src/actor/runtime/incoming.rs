//! Process one child's ordered ACP request and notification stream.

use super::*;
use crate::actor::projection;
use crate::domain::elicitation;

#[cfg(test)]
impl AcpChild {
    pub(crate) async fn read_for_test(&self, log: Arc<ItemLog>) {
        let (done, _) = watch::channel(false);
        let (sender, recovered) = oneshot::channel();
        let _ = sender.send(false);
        read_loop(
            Arc::clone(&self.client),
            log,
            &self.session_id,
            done,
            recovered,
        )
        .await;
    }
}

pub(super) async fn read_loop(
    client: Arc<MpscClientTransport>,
    log: Arc<ItemLog>,
    root: &str,
    root_done: watch::Sender<bool>,
    recovered_root: oneshot::Receiver<bool>,
) {
    let mut recovered_root = Some(recovered_root);
    while let Some(messages) = client.recv_batch(READ_BATCH, READ_COALESCE).await {
        // Notifications are staged per burst; a host request or the root's
        // terminal is a barrier that must see everything before it (and be seen
        // after it) in host order.
        let mut pending: Vec<(String, Value)> = Vec::new();
        for message in messages {
            match message {
                IncomingMessage::Notification { method, params } => {
                    if method == "$/cancel_request" {
                        if !pending.is_empty() {
                            log.ingest_batch(std::mem::take(&mut pending)).await;
                        }
                        if let Some(id) = params.get("requestId") {
                            if let Err(error) = log.withdraw_request(id).await {
                                tracing::warn!(%error, "failed to persist ACP request withdrawal");
                            }
                        }
                        continue;
                    }
                    // Subagent state must neither claim a queued input nor end the root's turn.
                    if method == projection::SESSION_UPDATE
                        && params["update"]["sessionUpdate"] == "state_update"
                        && params["sessionId"].as_str() != Some(root)
                    {
                        continue;
                    }
                    if method == projection::SESSION_UPDATE && projection::is_idle_terminal(&params)
                    {
                        pending.push((method, params));
                        log.ingest_batch(std::mem::take(&mut pending)).await;
                        if let Some(expected) = recovered_root.take() {
                            if expected.await.unwrap_or(false) {
                                log.finish_recovered_root().await;
                            }
                            root_done.send_replace(true);
                        }
                        continue;
                    }
                    pending.push((method, params));
                }
                IncomingMessage::Request { id, method, params } => {
                    if !pending.is_empty() {
                        log.ingest_batch(std::mem::take(&mut pending)).await;
                    }
                    if method == "elicitation/create" {
                        let result = if params["sessionId"].as_str() != Some(root) {
                            AcpError::new(-32602, "elicitation requires this root session")
                        } else if let Some(request) = elicitation::form(&params) {
                            match log
                                .begin_elicitation(
                                    &json!(id),
                                    request,
                                    peri_acp::broker::ask_user_timeout(),
                                )
                                .await
                            {
                                Ok(()) => continue,
                                Err(error) => {
                                    tracing::warn!(%error, "swarm question could not be recorded");
                                    AcpError::new(
                                        -32603,
                                        "unable to register the question on an active turn",
                                    )
                                }
                            }
                        } else {
                            AcpError::new(-32601, "only native AskUserQuestion forms are supported")
                        };
                        if let Err(error) = client.send_response(id, Err(result)).await {
                            tracing::warn!(%error, "swarm question refusal delivery failed");
                        }
                        continue;
                    }
                    if method == "session/request_permission" {
                        let request_id = serde_json::to_value(&id).unwrap_or(Value::Null);
                        match log.begin_permission(&request_id, &params).await {
                            Ok(PermissionStart::Pending) => {
                                // Answered later through `AcpChild::respond_permission`
                                // with this same JSON-RPC id; the reader never blocks.
                            }
                            Ok(PermissionStart::Refuse) => {
                                tracing::warn!(
                                    "swarm approval request has no open turn; refusing the call"
                                );
                                let refusal = Ok(json!({ "outcome": { "outcome": "cancelled" } }));
                                if let Err(error) = client.send_response(id, refusal).await {
                                    tracing::warn!(%error, "swarm approval refusal delivery failed");
                                }
                            }
                            Ok(PermissionStart::AutoApprove) => {
                                if let Err(error) = client
                                    .send_response(id, Ok(ApprovalDecision::Approve.acp_response()))
                                    .await
                                {
                                    tracing::warn!(%error, "swarm auto-approval delivery failed");
                                }
                            }
                            Err(error) => {
                                // The approval fact could not be persisted. Refuse the
                                // call explicitly instead of leaving the host waiting;
                                // this is a gateway failure, not a user rejection.
                                tracing::warn!(
                                    %error,
                                    "swarm approval could not be recorded; refusing the call"
                                );
                                let refusal = Ok(json!({ "outcome": { "outcome": "cancelled" } }));
                                if let Err(error) = client.send_response(id, refusal).await {
                                    tracing::warn!(%error, "swarm approval refusal delivery failed");
                                }
                            }
                        }
                        continue;
                    }
                    let refusal = Err(AcpError::new(
                        -32601,
                        format!("{method} is not supported by the Swarm gateway"),
                    ));
                    if let Err(error) = client.send_response(id, refusal).await {
                        tracing::warn!(%error, "swarm ACP refusal delivery failed");
                    }
                }
                IncomingMessage::Response { .. } => {}
            }
        }
        if !pending.is_empty() {
            log.ingest_batch(pending).await;
        }
    }
}
