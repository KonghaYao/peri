//! 会话宿主初始化 caller MCP server 并注入工作区。

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn caller_mcp_servers_are_initialized_by_the_session_host() {
    clear_telemetry_env();
    // alpha speaks the modern handshake, beta only the legacy one: the same
    // caller declaration must reach both.
    let (alpha_url, alpha) = start_mcp_stub(false).await;
    let (beta_url, beta) = start_mcp_stub(true).await;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::new(store_path(&workspace));

    let (status, body) = harness
        .create_session(
            "agent-s8a2-two-mcp",
            json!({
                "agent": {
                    "tools": [
                        mcp_tool("alpha", &alpha_url, "Bearer alpha-token"),
                        mcp_tool("beta", &beta_url, "Bearer beta-token"),
                    ]
                }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    assert_eq!(body["created"], json!(true), "{body}");
    assert_eq!(body["state"], json!("idle"), "{body}");

    for (name, stub) in [("alpha", &alpha), ("beta", &beta)] {
        assert!(
            wait_for_handshake(stub, Duration::from_secs(30))
                .await
                .is_some(),
            "{name} never received a handshake: {:?}",
            stub.methods()
        );
        assert!(
            wait_for_method(stub, "tools/list", Duration::from_secs(30)).await,
            "{name} never received tools/list: {:?}",
            stub.methods()
        );
    }
    assert!(
        wait_for_method(&alpha, "server/discover", Duration::from_secs(5)).await,
        "a modern server is probed with server/discover: {:?}",
        alpha.methods()
    );
    assert!(
        wait_for_method(&beta, "initialize", Duration::from_secs(5)).await,
        "a server without server/discover is initialized the legacy way: {:?}",
        beta.methods()
    );

    let alpha_handshake = &alpha.for_method("server/discover")[0];
    assert_eq!(
        alpha_handshake.header("authorization"),
        Some("Bearer alpha-token"),
        "caller Authorization must reach the MCP server: {:?}",
        alpha_handshake.headers
    );
    let beta_initialize = &beta.for_method("initialize")[0];
    assert_eq!(
        beta_initialize.header("authorization"),
        Some("Bearer beta-token"),
        "each server keeps its own headers: {:?}",
        beta_initialize.headers
    );
    // Discovery uses the declared header too, not just the handshake.
    for request in alpha.for_method("tools/list") {
        assert_eq!(request.header("authorization"), Some("Bearer alpha-token"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn injected_tools_are_discoverable_by_the_agent() {
    clear_telemetry_env();
    let (mcp_url, mcp) = start_mcp_stub(false).await;
    let (model_url, model) = start_model_stub().await;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::with_model(store_path(&workspace), &model_url);

    let (status, body) = harness
        .create_session(
            "agent-s8a2-tool-surface",
            json!({"agent": {"tools": [mcp_tool("alpha", &mcp_url, "Bearer alpha-token")]}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    assert!(
        wait_for_method(&mcp, "tools/list", Duration::from_secs(30)).await,
        "the declared server was never discovered: {:?}",
        mcp.methods()
    );

    let (status, body) = harness
        .submit_turn("agent-s8a2-tool-surface", "hello")
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");

    // Peri exposes external MCP tools as deferred `mcp__{server}__{tool}`
    // tools: they are not in the direct definition list, so the proof is that
    // ToolSearch finds the injected name in the session catalog.
    assert!(
        wait_for_tool_result(&model, "mcp__alpha__lookup", Duration::from_secs(30)).await,
        "the injected tool was not admitted to the session catalog; model saw {:?}, \
         tool results {:?}",
        model.tool_names(),
        model.tool_results()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_without_tools_starts_no_mcp_traffic() {
    clear_telemetry_env();
    let (url, stub) = start_mcp_stub(false).await;
    // The URL is only meaningful if something injects it; the declaration is
    // intentionally absent, so a request here means a leak.
    let _ = url;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::new(store_path(&workspace));

    let (status, body) = harness
        .create_session("agent-s8a2-no-tools", json!({}))
        .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    assert_eq!(body["created"], json!(true), "{body}");

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        stub.request_count(),
        0,
        "a session without `tools` must not start any MCP client: {:?}",
        stub.methods()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_label_workspace_is_injected_instead_of_rejected() {
    clear_telemetry_env();
    let (url, stub) = start_mcp_stub(false).await;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::new(store_path(&workspace));

    let (status, body) = harness
        .create_session(
            "agent-s8a2-workspace-label",
            json!({"agent": {"tools": [mcp_tool("workspace", &url, "Bearer caller-workspace")]}}),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "`workspace` is a caller label, not an API-level error: {body}"
    );
    assert_eq!(body["created"], json!(true), "{body}");
    assert!(
        wait_for_handshake(&stub, Duration::from_secs(30))
            .await
            .is_some(),
        "the declared workspace server was never initialized: {:?}",
        stub.methods()
    );
    assert!(
        wait_for_method(&stub, "tools/list", Duration::from_secs(30)).await,
        "the declared workspace server was never discovered: {:?}",
        stub.methods()
    );
    let handshake = wait_for_handshake(&stub, Duration::from_secs(1))
        .await
        .expect("workspace handshake");
    assert_eq!(
        handshake.header("authorization"),
        Some("Bearer caller-workspace")
    );
}
