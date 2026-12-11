//! 直接工具进入首次模型请求与延迟工具隔离。

use super::*;

/// 唯一能证明 `HTTP → ACP → 池 → tool_bridge → 模型请求` 全链路的用例：
/// `defer_loading: false` 声明的 server 的全部工具必须出现在**首条**
/// `/chat/completions` 的 `tools[]` 里，且名字仍是 `mcp__{label}__{tool}`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declared_direct_mcp_tools_enter_the_first_model_request() {
    clear_telemetry_env();
    let (mcp_url, mcp) = start_mcp_stub(false).await;
    let (model_url, model) = start_model_stub().await;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::with_model(store_path(&workspace), &model_url);

    let (status, body) = harness
        .create_session(
            "agent-651-direct",
            json!({"agent": {"tools": [
                direct_mcp_tool("alpha", &mcp_url, "Bearer alpha-token")
            ]}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    assert!(
        wait_for_method(&mcp, "tools/list", Duration::from_secs(30)).await,
        "the declared server was never discovered: {:?}",
        mcp.methods()
    );
    let (ready, projection) =
        wait_for_mcp_ready(&harness.service, "agent-651-direct", "alpha").await;
    assert!(
        ready,
        "the declared server never became ready in mcp/list: {projection}"
    );

    let (status, body) = harness.submit_turn("agent-651-direct", "hello").await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");

    assert!(
        wait_for_first_model_request(&model, Duration::from_secs(30)).await,
        "the provider never received the first turn"
    );
    let names = model.first_request_tool_names();
    assert!(
        names.iter().any(|name| name == "mcp__alpha__lookup"),
        "defer_loading:false must put every tool of the server into the first tools array, \
         keeping the mcp__<server>__<tool> name; provider saw {names:?}"
    );
}

/// 对照：省略（这里沿用显式 `true`）仍保持 deferred —— 首条请求的 `tools[]`
/// 不含该工具，说明 direct 是 opt-in 而不是默认放宽。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deferred_mcp_tools_stay_out_of_the_first_model_request() {
    clear_telemetry_env();
    let (mcp_url, mcp) = start_mcp_stub(false).await;
    let (model_url, model) = start_model_stub().await;
    let workspace = tempfile::tempdir().expect("tempdir");
    let harness = Harness::with_model(store_path(&workspace), &model_url);

    let (status, body) = harness
        .create_session(
            "agent-651-deferred",
            json!({"agent": {"tools": [
                mcp_tool("alpha", &mcp_url, "Bearer alpha-token")
            ]}}),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "create failed: {body}");
    assert!(
        wait_for_method(&mcp, "tools/list", Duration::from_secs(30)).await,
        "the declared server was never discovered: {:?}",
        mcp.methods()
    );
    let (ready, projection) =
        wait_for_mcp_ready(&harness.service, "agent-651-deferred", "alpha").await;
    assert!(
        ready,
        "the declared server never became ready in mcp/list: {projection}"
    );

    let (status, body) = harness.submit_turn("agent-651-deferred", "hello").await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit failed: {body}");

    assert!(
        wait_for_first_model_request(&model, Duration::from_secs(30)).await,
        "the provider never received the first turn"
    );
    let names = model.first_request_tool_names();
    assert!(
        !names.iter().any(|name| name == "mcp__alpha__lookup"),
        "deferred tools must only be reachable through ToolSearch; provider saw {names:?}"
    );
}
