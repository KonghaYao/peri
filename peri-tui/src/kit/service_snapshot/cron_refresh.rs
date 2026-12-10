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
    // 动作触发的重读先 bump 自己的修订号：先开始的周期采样与更早的重读一律失效，
    // 不能再用旧结果覆盖这次（或之后）的视图。领取与发布共用临界区。
    let revision = commit::claim_cron_revision();
    let expected = commit::ProjectionIdentity {
        active_cwd: ACTIVE_EXECUTION_CWD.state().read().clone(),
        session_id: identity.0.clone(),
        session_generation: Some(identity.clone()),
        scope: THREAD_BROWSER_SCOPE.get(),
        archived: THREAD_BROWSER_ARCHIVED.get(),
        page_count: THREAD_LIST_PAGE_COUNT.get(),
        bridge_reset,
        mcp_revision: super::mcp_revision(),
        cron_revision: revision,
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
    // 能力事实只允许当前会话实例改写：迟到的旧实例结果不能清除或覆盖新实例的记录。
    let current = reread_scope_is_current(client, identity, bridge_reset);
    let published = match &outcome {
        Ok(value) => match super::session_services::decode_cron(value.clone()) {
            Ok(jobs) => {
                let cron = CronProjection {
                    phase: CronProjectionPhase::Ready,
                    error: None,
                    session_id: identity.0.clone(),
                    bridge_reset,
                };
                let published =
                    commit::publish_cron_projection(Some(client), &expected, cron, jobs);
                // 只有**已发布**的成功结果才能清掉另一条读取路径留下的否定记录，
                // 且不得清除比本次观察更新的记录（更早发起的旧成功不覆盖新拒绝）。
                if published {
                    super::session_services::clear_cron_capability_denied_up_to(revision);
                }
                published
            }
            Err(error) => publish_failure(
                client,
                &expected,
                identity,
                bridge_reset,
                &error,
                current,
                revision,
            ),
        },
        Err(error) => publish_failure(
            client,
            &expected,
            identity,
            bridge_reset,
            error,
            current,
            revision,
        ),
    };
    match outcome {
        Ok(_) => Ok(published),
        Err(error) => Err(error),
    }
}

/// 失败发布：能力关闭进入「不可用」；普通失败交给发布临界区选择保留值。
fn publish_failure(
    client: &AcpTuiClient,
    expected: &commit::ProjectionIdentity,
    identity: &(String, u64),
    bridge_reset: u64,
    error: &peri_acp::transport::types::AcpError,
    current: bool,
    revision: u64,
) -> bool {
    if record_capability_unsupported(identity, bridge_reset, error, current, revision) {
        let cron = CronProjection {
            phase: CronProjectionPhase::Unavailable,
            error: None,
            session_id: identity.0.clone(),
            bridge_reset,
        };
        return commit::publish_cron_projection(Some(client), expected, cron, Vec::new());
    }
    commit::publish_cron_failure(Some(client), expected, format!("cron/list: {error}"))
}

/// `-32601` 是会话实例的稳定事实；只有当前实例可以写入。
///
/// 返回是否为能力关闭——是则调用方发布「不可用」，不再走保留只读值的失败路径。
///
/// 记录带上本次重读领取的发布纪元：之后任何成功结果若发起得更早（纪元更小），
/// 都不得清除它。
fn record_capability_unsupported(
    identity: &(String, u64),
    bridge_reset: u64,
    error: &peri_acp::transport::types::AcpError,
    current: bool,
    revision: u64,
) -> bool {
    if !super::session_services::cron_capability_unsupported(error) {
        return false;
    }
    if current {
        super::session_services::mark_cron_capability_denied(identity, bridge_reset, revision);
    }
    true
}

/// 重读是否仍属于当前会话实例（响应返回后再次核对，避免迟到结果改写新实例状态）。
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
