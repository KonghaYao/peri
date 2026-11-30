// ── SEP-2663 `tasks/update`：inputResponses 的消费语义 ─────────────────────────
//
// Workspace 的 Bash 执行器不会在任务中途请求输入，生产路径不产生
// `input_required`。这里用 `insert_input_required_task_for_test` 夹具构造该状态，
// 只验证 wire 语义：key 校验、原子消费、回到 working、owner 隔离与通知。

fn form_request(message: &str) -> rmcp::model::InputRequest {
    rmcp::model::InputRequest::Elicitation(rmcp::model::ElicitRequest::new(
        rmcp::model::ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: message.into(),
            requested_schema: serde_json::from_value(serde_json::json!({
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"]
            }))
            .expect("schema"),
        },
    ))
}

fn input_requests(keys: &[&str]) -> rmcp::model::InputRequests {
    keys.iter()
        .map(|key| ((*key).to_owned(), form_request(key)))
        .collect()
}

fn responses(entries: &[(&str, serde_json::Value)]) -> rmcp::model::InputResponses {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn accept(name: &str) -> serde_json::Value {
    serde_json::json!({ "action": "accept", "content": { "name": name } })
}

async fn open_task_listen(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ClientConfig>,
    task_id: &str,
) -> rmcp::service::Subscription {
    client
        .listen(SubscriptionFilter::builder().task_id(task_id).build())
        .await
        .expect("subscribe to the fixture task")
}

#[tokio::test]
async fn tasks_update_consumes_input_responses() {
    let dir = tempfile::tempdir().expect("workspace");
    let server = WorkspaceMcpServer::standalone(dir.path().to_string_lossy());
    let (client, server_task) = connect(
        server.clone(),
        ClientCapabilities::builder().enable_tasks().build(),
    )
    .await;
    server.insert_input_required_task_for_test("input-task", None, input_requests(&["answer"]));

    let observed = client
        .peer()
        .get_task(GetTaskParams::new("input-task"))
        .await
        .expect("fixture task is queryable");
    assert_eq!(observed.task.status(), TaskStatus::InputRequired);
    let rmcp::model::TaskPayload::InputRequired { input_requests } = &observed.task.payload else {
        panic!("fixture must surface inputRequests")
    };
    assert!(input_requests.contains_key("answer"));

    let mut subscription = open_task_listen(&client, "input-task").await;
    client
        .peer()
        .update_task(rmcp::model::UpdateTaskParams::new(
            "input-task",
            responses(&[("answer", accept("peri"))]),
        ))
        .await
        .expect("tasks/update accepted");

    let after = client
        .peer()
        .get_task(GetTaskParams::new("input-task"))
        .await
        .expect("task is still queryable");
    assert_eq!(
        after.task.status(),
        TaskStatus::Working,
        "answering every outstanding request resumes the task"
    );
    assert!(
        matches!(after.task.payload, rmcp::model::TaskPayload::Working),
        "a resumed task carries no inputRequests: {:?}",
        after.task.payload
    );
    assert_eq!(
        after.task.task.status_message.as_deref(),
        Some("Input responses received; task resumed.")
    );

    let notification = tokio::time::timeout(Duration::from_secs(5), subscription.next())
        .await
        .expect("working notification deadline")
        .expect("subscription transport")
        .expect("notification");
    let ServerNotification::TaskStatusNotification(status) = notification else {
        panic!("expected a task status notification, got {notification:?}")
    };
    assert_eq!(status.params.task.task.task_id, "input-task");
    assert_eq!(status.params.task.status(), TaskStatus::Working);

    drop(subscription);
    drop(client);
    server_task.await.expect("join server");
    assert!(server.shutdown_shell_tasks().await.is_some());
}

#[tokio::test]
async fn tasks_update_rejects_unknown_and_duplicate_keys() {
    let dir = tempfile::tempdir().expect("workspace");
    let server = WorkspaceMcpServer::standalone(dir.path().to_string_lossy());
    let (client, server_task) = connect(
        server.clone(),
        ClientCapabilities::builder().enable_tasks().build(),
    )
    .await;
    server.insert_input_required_task_for_test(
        "input-task",
        None,
        input_requests(&["first", "second"]),
    );

    let unknown = client
        .peer()
        .update_task(rmcp::model::UpdateTaskParams::new(
            "input-task",
            responses(&[("unknown", accept("x"))]),
        ))
        .await
        .expect_err("an unknown input request must be rejected");
    let rmcp::ServiceError::McpError(unknown) = unknown else {
        panic!("expected an MCP error, got {unknown}")
    };
    assert_eq!(unknown.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert!(
        unknown.message.contains("unknown input request: unknown"),
        "错误应指名未知 key: {}",
        unknown.message
    );
    let unchanged = client
        .peer()
        .get_task(GetTaskParams::new("input-task"))
        .await
        .expect("task unchanged after a rejected update");
    assert_eq!(
        unchanged.task.status(),
        TaskStatus::InputRequired,
        "a rejected batch must not consume any key"
    );

    // Partial answer: the record keeps only the outstanding request.
    client
        .peer()
        .update_task(rmcp::model::UpdateTaskParams::new(
            "input-task",
            responses(&[("first", accept("one"))]),
        ))
        .await
        .expect("partial answer accepted");
    let partial = client
        .peer()
        .get_task(GetTaskParams::new("input-task"))
        .await
        .expect("task queryable");
    assert_eq!(partial.task.status(), TaskStatus::InputRequired);
    let rmcp::model::TaskPayload::InputRequired { input_requests } = &partial.task.payload else {
        panic!("partially answered task must stay input_required")
    };
    assert_eq!(
        input_requests.keys().collect::<Vec<_>>(),
        vec!["second"],
        "answered keys must disappear from inputRequests"
    );

    // Repeating an answered key is an idempotent no-op (values are not compared).
    client
        .peer()
        .update_task(rmcp::model::UpdateTaskParams::new(
            "input-task",
            responses(&[("first", accept("different"))]),
        ))
        .await
        .expect("repeated answer for an answered key is idempotent");

    client
        .peer()
        .update_task(rmcp::model::UpdateTaskParams::new(
            "input-task",
            responses(&[("second", accept("two"))]),
        ))
        .await
        .expect("last outstanding answer accepted");
    let done = client
        .peer()
        .get_task(GetTaskParams::new("input-task"))
        .await
        .expect("task queryable");
    assert_eq!(done.task.status(), TaskStatus::Working);

    let no_pending = client
        .peer()
        .update_task(rmcp::model::UpdateTaskParams::new(
            "input-task",
            responses(&[("first", accept("one"))]),
        ))
        .await
        .expect_err("a task without outstanding requests must reject updates");
    let rmcp::ServiceError::McpError(no_pending) = no_pending else {
        panic!("expected an MCP error, got {no_pending}")
    };
    assert_eq!(no_pending.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert!(
        no_pending.message.contains("no pending input requests"),
        "{}",
        no_pending.message
    );

    drop(client);
    server_task.await.expect("join server");
    assert!(server.shutdown_shell_tasks().await.is_some());
}

#[tokio::test]
async fn tasks_update_is_owner_scoped() {
    let dir = tempfile::tempdir().expect("workspace");
    let server = WorkspaceMcpServer::standalone(dir.path().to_string_lossy());
    let (client, server_task) = connect(
        server.clone(),
        ClientCapabilities::builder().enable_tasks().build(),
    )
    .await;
    server.insert_input_required_task_for_test(
        "owned-input-task",
        Some("session-a"),
        input_requests(&["answer"]),
    );

    let mut other = rmcp::model::UpdateTaskParams::new(
        "owned-input-task",
        responses(&[("answer", accept("x"))]),
    );
    other.meta = Some(owner_meta("session-b"));
    let error = client
        .peer()
        .update_task(other)
        .await
        .expect_err("owner B must not answer owner A's task");
    let rmcp::ServiceError::McpError(error) = error else {
        panic!("expected an MCP error, got {error}")
    };
    assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_PARAMS);
    assert!(
        error.message.contains("unknown task"),
        "owner mismatch must look like an unknown task: {}",
        error.message
    );

    let mut owner = rmcp::model::UpdateTaskParams::new(
        "owned-input-task",
        responses(&[("answer", accept("ok"))]),
    );
    owner.meta = Some(owner_meta("session-a"));
    client
        .peer()
        .update_task(owner)
        .await
        .expect("owner answers its own task");

    drop(client);
    server_task.await.expect("join server");
    assert!(server.shutdown_shell_tasks().await.is_some());
}
