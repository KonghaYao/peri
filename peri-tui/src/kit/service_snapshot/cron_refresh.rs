//! 读取失败后的按需 Cron 重读。
//!
//! 复用会话已有的 ACP 查询路径，只在用户明确重试时发起一次；这里不新建轮询器，
//! 也不接管周期采样的节奏。重读结果同样经过身份失效门——迟到结果不覆盖当前视图。

use std::time::Duration;

use serde_json::json;

use crate::acp_client::AcpTuiClient;
use crate::kit::atoms::CronProjection;
use crate::kit::atoms::CronProjectionPhase;

use super::commit;

/// 按需重读一次计划列表，并按来源阶段发布。
///
/// 失败时只影响 Cron 来源：同一作用域已有成功值时保留为标记过期的只读值，
/// 否则标为读取失败。
pub(crate) async fn refresh_cron_projection(
    client: &AcpTuiClient,
    identity: &(String, u64),
    bridge_reset: u64,
) -> Result<bool, peri_acp::transport::types::AcpError> {
    if !reread_scope_is_current(client, identity, bridge_reset) {
        return Ok(false);
    }
    // 动作触发的重读先领取自己的查询起始序号：之后发起的查询号位更大，先发起的
    // （包括正在跑的周期批）无论先到后到都不会淘汰它们，也不会被它们淘汰。
    let query_seq = super::claim_cron_query_seq();
    let expected = commit::ProjectionIdentity {
        active_cwd: ACTIVE_EXECUTION_CWD.state().read().clone(),
        session_id: identity.0.clone(),
        session_generation: Some(identity.clone()),
        scope: THREAD_BROWSER_SCOPE.get(),
        archived: THREAD_BROWSER_ARCHIVED.get(),
        page_count: THREAD_LIST_PAGE_COUNT.get(),
        bridge_reset,
        mcp_revision: super::mcp_revision(),
        cron_query_seq: query_seq,
    };
    let outcome = peri_time::timeout(
        Duration::from_secs(10),
        client.send_session_request(identity, "cron/list", json!({"sessionId": identity.0})),
    )
    .await
    .map_err(|_| {
        peri_acp::transport::types::AcpError::new(-32603, "Cron projection refresh timed out")
    })
    .and_then(|result| result);
    // 传输/超时与解码失败一样必须落到失败发布：重试没有可见结果就等于没有重试。
    // 能力事实只允许在发布临界区内、随被接受的批次一起写入；迟到的旧批次不会留下
    // 任何持久副作用（见 `commit::publish_cron_capability_denied`）。
    let published = match &outcome {
        Ok(value) => match super::session_services::decode_cron(value.clone()) {
            Ok(jobs) => {
                let cron = CronProjection {
                    phase: CronProjectionPhase::Ready,
                    error: None,
                    session_id: identity.0.clone(),
                    bridge_reset,
                };
                commit::publish_cron_projection(Some(client), &expected, cron, jobs)
            }
            Err(error) => publish_failure(client, &expected, &error),
        },
        Err(error) => publish_failure(client, &expected, error),
    };
    match outcome {
        Ok(_) => Ok(published),
        Err(error) => Err(error),
    }
}

/// 失败发布：能力关闭进入「不可用」并原子地写入否定事实；普通失败交给发布临界区
/// 选择保留值。两条路径都与成功发布共用「过门 → 写值/写否定 → 更新序号」。
fn publish_failure(
    client: &AcpTuiClient,
    expected: &commit::ProjectionIdentity,
    error: &peri_acp::transport::types::AcpError,
) -> bool {
    if super::session_services::cron_capability_unsupported(error) {
        return commit::publish_cron_capability_denied(Some(client), expected);
    }
    commit::publish_cron_failure(Some(client), expected, format!("cron/list: {error}"))
}

/// 重读是否仍属于当前会话实例（发出前核对，避免为已经退出的实例发起请求）。
///
/// 响应返回后的判定由发布门完成：它把会话身份与查询起始序号放在同一临界区里核对，
/// 迟到的旧批次既不写视图，也不写能力事实。
fn reread_scope_is_current(
    client: &AcpTuiClient,
    identity: &(String, u64),
    bridge_reset: u64,
) -> bool {
    client.stable_session_identity().as_ref() == Some(identity)
        && ACTIVE_SESSION_ID.state().read().as_str() == identity.0
        && BRIDGE_RESET_COUNTER.get() == bridge_reset
}

/// 用户主动重试：按当前客户端身份发起一次重读；没有可证明的会话实例时什么都不做。
pub(crate) fn spawn_cron_refresh() {
    #[cfg(test)]
    if tests::intercept_refresh() {
        return;
    }
    let Some(client) = ACP_CLIENT_HANDLE.get().cloned() else {
        return;
    };
    let Some(identity) = client.stable_session_identity() else {
        return;
    };
    let bridge_reset = BRIDGE_RESET_COUNTER.get();
    tokio::spawn(async move {
        if let Err(error) = refresh_cron_projection(&client, &identity, bridge_reset).await {
            tracing::warn!(%error, "cron projection refresh failed");
        }
    });
}

#[cfg(test)]
#[path = "cron_refresh_test.rs"]
mod tests;

#[cfg(test)]
pub(crate) use tests::RefreshGuard;

use crate::kit::atoms::ACTIVE_EXECUTION_CWD;

use crate::kit::atoms::ACP_CLIENT_HANDLE;

use crate::kit::atoms::ACTIVE_SESSION_ID;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

use crate::kit::atoms::THREAD_BROWSER_ARCHIVED;

use crate::kit::atoms::THREAD_BROWSER_SCOPE;

use crate::kit::atoms::THREAD_LIST_PAGE_COUNT;
