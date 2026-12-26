//! Workspace changes share the prompt gate and never wait for a turn to finish.
use super::{
    requests, task_scope, AcpError, Arc, RequestId, ResponseDiagnostics, ServerLoop, Value,
};

impl ServerLoop<'_> {
    pub(super) async fn spawn_workspace_request(
        &self,
        id: RequestId,
        method: String,
        params: Value,
    ) {
        let diagnostics = ResponseDiagnostics::new(id, &method, &params);
        let sid = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let connection = self.connection.lock().await;
        if sid.is_empty() || connection.current_session_id().as_deref() != Some(sid) {
            drop(connection);
            let _ = diagnostics
                .send(
                    self.transport.as_ref(),
                    Err(AcpError::new(-32602, "not the active session")),
                )
                .await;
            return;
        }
        drop(connection);
        if method == "_peri/workspace/targets" {
            let result = self
                .sessions
                .lock()
                .await
                .get(sid)
                .ok_or_else(|| AcpError::new(-32602, "session not found"))
                .and_then(|state| {
                    requests::execution::targets(state)
                        .map_err(super::super::workspace::workspace_error)
                });
            let _ = diagnostics.send(self.transport.as_ref(), result).await;
            return;
        }
        let lock = self
            .prompt_locks
            .lock()
            .await
            .entry(sid.to_owned())
            .or_default()
            .clone();
        let Ok(guard) = lock.try_lock_owned() else {
            let _ = diagnostics
                .send(
                    self.transport.as_ref(),
                    Err(AcpError::new(-32010, "workspace_busy")),
                )
                .await;
            return;
        };
        let sessions = Arc::clone(self.sessions);
        let transport = Arc::clone(self.transport);
        let cancellation = self.connection_cancellation.clone();
        let rejected = diagnostics.clone();
        let spawned = self.cfg.host_task_spawner.spawn(
            task_scope::HostTaskOwnerKind::Session,
            task_scope::HostTaskKind::SessionRequest,
            async move {
                let result = requests::execution::switch(params, &sessions, cancellation)
                    .await
                    .map_err(|error| AcpError::new(-32010, error.to_string()));
                drop(guard);
                let _ = diagnostics.send(transport.as_ref(), result).await;
            },
        );
        if spawned.is_err() {
            let _ = rejected
                .send(
                    self.transport.as_ref(),
                    Err(AcpError::new(-32800, "host is closing")),
                )
                .await;
        }
    }
}
