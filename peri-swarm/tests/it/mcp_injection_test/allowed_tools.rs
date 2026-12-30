//! `allowed_tools` 策略与 session 更新重建。

use super::*;

/// #1/#3：`["lookup"]` 只准入命中项。被排除工具既查不到、也从不产生
/// `tools/call`；被准入工具真实执行（结果回到模型）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn allowed_tools_admits_only_listed_tools_and_never_calls_the_excluded_one() {
    clear_telemetry_env();
    let (mcp_url, alpha) =
        start_mcp_stub_with_tools(false, vec!["lookup".to_string(), "secret".to_string()]).await;
    let (model_url, model) = start_probe_model(vec![
        ("search", "mcp__alpha__secret"),
        ("invoke", "mcp__alpha__lookup"),
        ("invoke", "mcp__alpha__secret"),
    ])
    .await;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::with_model(store_path(&workspace), &model_url);

    let (status, body) = harness
        .create_session(
            "agent-policy-subset",
            json!({"agent": {"tools": [
                mcp_tool_with_allowed("alpha", &mcp_url, json!(["lookup"]))
            ]}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    assert!(
        wait_for_method(&alpha, "tools/list", Duration::from_secs(30)).await,
        "the declared server was never discovered: {:?}",
        alpha.methods()
    );

    let (ready, projection) =
        wait_for_mcp_ready(&harness.service, "agent-policy-subset", "alpha").await;
    assert!(ready, "alpha tools not ready: {projection}");
    let (status, body) = harness.submit_turn("agent-policy-subset", "hello").await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");
    assert!(
        wait_for_probe_result(&model, "called:lookup", Duration::from_secs(30)).await,
        "the admitted tool must execute; results {:?}",
        model.tool_results()
    );
    assert!(
        wait_for_model_requests(&model, 4, Duration::from_secs(30)).await,
        "the probe must reach its final model step"
    );

    assert_eq!(
        alpha.tool_calls("secret"),
        0,
        "an excluded tool must never reach tools/call: {:?}",
        alpha.for_method("tools/call")
    );
    assert!(alpha.tool_calls("lookup") >= 1);
    assert!(
        !model
            .tool_results()
            .iter()
            .any(|result| result.contains("called:secret")),
        "no result may carry the excluded tool output"
    );
}

/// #2：`[]` = 该 server 全部工具不可达，但仍连接、仍 `tools/list`
/// （server 侧库存事实不变，模型面零工具）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn empty_allowed_tools_denies_every_tool_but_keeps_the_server_discovered() {
    clear_telemetry_env();
    let (mcp_url, alpha) =
        start_mcp_stub_with_tools(false, vec!["lookup".to_string(), "secret".to_string()]).await;
    let (model_url, model) = start_probe_model(vec![
        ("invoke", "mcp__alpha__lookup"),
        ("invoke", "mcp__alpha__secret"),
    ])
    .await;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::with_model(store_path(&workspace), &model_url);

    let (status, body) = harness
        .create_session(
            "agent-policy-deny-all",
            json!({"agent": {"tools": [
                mcp_tool_with_allowed("alpha", &mcp_url, json!([]))
            ]}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    let (ready, projection) =
        wait_for_mcp_ready(&harness.service, "agent-policy-deny-all", "alpha").await;
    assert!(
        ready,
        "an empty allowlist must still connect and discover the server: {projection}"
    );

    let (status, body) = harness.submit_turn("agent-policy-deny-all", "hello").await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");
    assert!(
        wait_for_model_requests(&model, 3, Duration::from_secs(30)).await,
        "the probe must reach its final model step"
    );

    assert_eq!(alpha.tool_calls("lookup"), 0);
    assert_eq!(alpha.tool_calls("secret"), 0);
    assert!(!alpha.for_method("tools/list").is_empty());
}

/// #4：同名工具跨 server 互不授权；B 的声明不因 A 的名单而放行。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_tool_name_on_another_server_is_not_authorized() {
    clear_telemetry_env();
    let (alpha_url, alpha) = start_mcp_stub(false).await;
    let (beta_url, beta) = start_mcp_stub(false).await;
    let (model_url, model) = start_probe_model(vec![
        ("invoke", "mcp__alpha__lookup"),
        ("invoke", "mcp__beta__lookup"),
    ])
    .await;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::with_model(store_path(&workspace), &model_url);

    let (status, body) = harness
        .create_session(
            "agent-policy-two-servers",
            json!({"agent": {"tools": [
                mcp_tool_with_allowed("alpha", &alpha_url, json!(["lookup"])),
                mcp_tool_with_allowed("beta", &beta_url, json!([])),
            ]}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    for (name, stub) in [("alpha", &alpha), ("beta", &beta)] {
        assert!(
            wait_for_method(stub, "tools/list", Duration::from_secs(30)).await,
            "{name} was never discovered: {:?}",
            stub.methods()
        );
        let (ready, projection) =
            wait_for_mcp_ready(&harness.service, "agent-policy-two-servers", name).await;
        assert!(ready, "{name} tools not ready: {projection}");
    }

    let (status, body) = harness
        .submit_turn("agent-policy-two-servers", "hello")
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");
    assert!(
        wait_for_probe_result(&model, "called:lookup", Duration::from_secs(30)).await,
        "alpha's admitted lookup must execute; results {:?}",
        model.tool_results()
    );
    assert!(
        wait_for_model_requests(&model, 3, Duration::from_secs(30)).await,
        "the probe must reach its final model step"
    );

    assert!(alpha.tool_calls("lookup") >= 1);
    assert_eq!(
        beta.tool_calls("lookup"),
        0,
        "beta's identical tool name is not authorized by alpha's declaration"
    );
}

/// #7：会话更新重启 host 并按新行重建策略（不是粘连旧声明）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_update_rebuilds_the_policy_from_the_new_row() {
    clear_telemetry_env();
    let (mcp_url, alpha) =
        start_mcp_stub_with_tools(false, vec!["lookup".to_string(), "secret".to_string()]).await;
    let (model_url, model) = start_probe_model(vec![
        ("invoke", "mcp__alpha__secret"),
        ("invoke", "mcp__alpha__lookup"),
    ])
    .await;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::with_model(store_path(&workspace), &model_url);

    let (status, body) = harness
        .create_session(
            "agent-policy-update",
            json!({"agent": {"tools": [
                mcp_tool_with_allowed("alpha", &mcp_url, json!(["lookup"]))
            ]}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    assert!(
        wait_for_method(&alpha, "tools/list", Duration::from_secs(30)).await,
        "the declared server was never discovered: {:?}",
        alpha.methods()
    );

    let (status, updated) = harness
        .update_session(
            "agent-policy-update",
            json!({"agent": {"tools": [
                mcp_tool_with_allowed("alpha", &mcp_url, json!(["secret"]))
            ]}}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "update failed: {updated}");

    // Exercise the same cold attach used by submit_turn. Seeing tools/list
    // at the stub only proves receipt, not publication of the new catalog.
    let id = peri_swarm::LogicalId::parse("agent-policy-update").expect("logical id");
    assert!(
        harness
            .service
            .ensure_live(&id)
            .await
            .expect("reattach updated session"),
        "the updated session must still exist"
    );
    assert!(
        wait_for_method_count(&alpha, "tools/list", 2, Duration::from_secs(30)).await,
        "the reattached host must rediscover the server: {:?}",
        alpha.methods()
    );
    let (ready, projection) = wait_for_mcp_ready(&harness.service, id.as_str(), "alpha").await;
    assert!(ready, "updated alpha tools not ready: {projection}");
    let (status, body) = harness.submit_turn(id.as_str(), "hello").await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");
    assert!(
        wait_for_probe_result(&model, "called:secret", Duration::from_secs(30)).await,
        "the updated declaration must admit secret; results {:?}",
        model.tool_results()
    );
    assert!(
        wait_for_model_requests(&model, 3, Duration::from_secs(30)).await,
        "the probe must reach its final model step"
    );

    assert!(alpha.tool_calls("secret") >= 1, "new declaration wins");
    assert_eq!(
        alpha.tool_calls("lookup"),
        0,
        "the superseded declaration must not linger"
    );
}
