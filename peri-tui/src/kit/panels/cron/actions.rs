use std::collections::HashMap;

use ratatui_kit::prelude::State;
use serde_json::json;

use crate::application::operations::{CompletionGate, OperationScope, OperationTicket};

pub(super) type ActionGates = HashMap<String, CompletionGate>;

pub(super) fn current_scope() -> OperationScope {
    OperationScope::new(
        ACTIVE_SESSION_ID.state().read().clone(),
        BRIDGE_RESET_COUNTER.get(),
    )
}

pub(super) fn reset_scope(gates: &mut ActionGates, scope: OperationScope) {
    gates.retain(|_, gate| !gate.reset_scope(scope.clone()));
}

use crate::acp_client::AcpTuiClient;
use crate::i18n;

pub(super) fn dispatch(
    method: &'static str,
    id: &str,
    scope: OperationScope,
    gates: State<ActionGates>,
) {
    let Some(client) = ACP_CLIENT_HANDLE.get().cloned() else {
        fail(i18n::tr("panel-cron-no-client"));
        return;
    };
    dispatch_with_client(client, method, id, scope, gates);
}

fn dispatch_with_client(
    client: std::sync::Arc<AcpTuiClient>,
    method: &'static str,
    id: &str,
    scope: OperationScope,
    gates: State<ActionGates>,
) {
    let Some(identity) = client
        .stable_session_identity()
        .filter(|owner| scope.session_id() == owner.0 && scope == current_scope())
    else {
        fail(i18n::tr("panel-cron-no-session"));
        return;
    };
    // 读取失败后保留的只读值不能作为变更依据：任何入口（含底部定位后的面板操作）
    // 都不得基于过期快照启停或删除。
    if stale_read_only() {
        fail(i18n::tr("panel-cron-read-only-action"));
        return;
    };
    let ticket = {
        let mut gates = gates.write();
        let gate = gates.entry(id.to_string()).or_default();
        if gate.is_pending() && gate.scope_matches(&scope) {
            tracing::debug!(id, method, "duplicate cron operation skipped");
            return;
        }
        gate.begin(scope)
    };
    CRON_ACTION_ERROR.set(None);
    // 单测接缝只接管发送；真实发送调度分支仍需人工/E2E 覆盖。
    #[cfg(test)]
    if tests::intercept_request(&ticket) {
        return;
    }
    let id = id.to_string();
    tokio::spawn(run_cron_action(client, identity, method, id, ticket, gates));
}

/// 一次已派发的 Cron 动作：发送前复检、发送、未知结果先回读、最后过完成门。
///
/// 从 spawn 闭包抽成具名函数，使「超时 → 先回读」这条接线可以被直接驱动：面板
/// 卸载会取消在途票（`Drop for CompletionGate`），挂载式测试无法让请求跨过时钟
/// 推进，而这段逻辑本身不依赖面板存活。
async fn run_cron_action(
    client: std::sync::Arc<AcpTuiClient>,
    identity: (String, u64),
    method: &'static str,
    id: String,
    ticket: OperationTicket,
    gates: State<ActionGates>,
) {
    // 发送前复检投影和目标；不持锁等待，不接管远端变更的生命周期。
    if ticket.is_cancelled() || ticket.scope() != &current_scope() {
        tracing::debug!(id, method, "stale cron operation skipped before send");
        return;
    }
    if !CRON_JOBS.state().read().iter().any(|job| job.id == id) {
        complete(
            gates,
            &ticket,
            &id,
            Err(peri_acp::transport::types::AcpError::new(
                -32602,
                "cron target no longer available",
            )),
        );
        return;
    }
    let result = request(&client, &identity, method, &id).await;
    if client.stable_session_identity().as_ref() != Some(&identity) {
        tracing::warn!(
            id,
            method,
            ?result,
            "cron result dropped: client identity changed"
        );
        return;
    }
    // 超时或放弃等待：后端可能已经接受变更，先回读当前列表再报告结果未知。
    if outcome_unknown(&result) {
        reread_projection(&client, &identity).await;
    }
    complete(gates, &ticket, &id, result);
}

/// 回执未到（请求超时）不能按失败处理：结果仍是未知。
fn outcome_unknown(result: &Result<(), peri_acp::transport::types::AcpError>) -> bool {
    match result {
        Ok(()) => false,
        Err(error) => {
            error
                .data
                .as_ref()
                .and_then(|data| data.get("kind"))
                .and_then(serde_json::Value::as_str)
                == Some("request_timeout")
        }
    }
}

async fn reread_projection(client: &AcpTuiClient, identity: &(String, u64)) {
    #[cfg(test)]
    if tests::intercept_reread() {
        return;
    }
    if let Err(error) = crate::kit::service_snapshot::refresh_cron_projection(
        client,
        identity,
        BRIDGE_RESET_COUNTER.get(),
    )
    .await
    {
        tracing::warn!(%error, "cron projection re-read after unknown outcome failed");
    }
}

fn complete(
    gates: State<ActionGates>,
    ticket: &OperationTicket,
    id: &str,
    result: Result<(), peri_acp::transport::types::AcpError>,
) -> bool {
    // 即使新帧 effect 尚未执行，也不能让旧作用域结果发布到当前投影。
    if ticket.scope() != &current_scope() {
        tracing::warn!(id, ?result, "cron result dropped: scope changed");
        return false;
    }
    let Some(mut gates) = gates.try_write() else {
        tracing::warn!(
            id,
            ?result,
            "cron result dropped: observer gone, outcome unknown"
        );
        return false;
    };
    let Some(gate) = gates.get_mut(id) else {
        tracing::debug!(id, "cron result dropped: no pending target");
        return false;
    };
    if !gate.accept(ticket) {
        tracing::debug!(id, "cron result dropped: stale ticket");
        return false;
    }
    // 保留该目标的门及请求代次，避免同作用域再次发起时旧票与新票撞代。
    // 结果未知与失败分开反馈：回执未到不等于后端拒绝。
    let unknown = outcome_unknown(&result);
    match result {
        Ok(()) => CRON_ACTION_ERROR.set(None),
        Err(error) => {
            let key = if unknown {
                "panel-cron-outcome-unknown"
            } else {
                "panel-cron-action-failed"
            };
            fail(i18n::tr_args(
                key,
                &[(
                    "detail".into(),
                    fluent_bundle::FluentValue::from(error.to_string()),
                )],
            ));
        }
    }
    true
}

async fn request(
    client: &AcpTuiClient,
    identity: &(String, u64),
    method: &str,
    id: &str,
) -> Result<(), peri_acp::transport::types::AcpError> {
    let response = client
        .send_session_request(
            identity,
            method,
            json!({
                "sessionId": identity.0, "id": id,
            }),
        )
        .await?;
    if response.get("success").and_then(serde_json::Value::as_bool) != Some(true)
        || response.get("id").and_then(serde_json::Value::as_str) != Some(id)
    {
        return Err(peri_acp::transport::types::AcpError::new(
            -32603,
            "invalid cron operation response",
        ));
    }
    Ok(())
}

/// 当前作用域是否只有过期只读列表（读取失败后保留的上次成功值）。
fn stale_read_only() -> bool {
    let projection = CRON_PROJECTION.state().read().clone();
    projection.phase == crate::kit::atoms::CronProjectionPhase::Stale
        && projection.matches_scope(
            ACTIVE_SESSION_ID.state().read().as_str(),
            BRIDGE_RESET_COUNTER.get(),
        )
}

fn fail(message: String) {
    tracing::warn!(%message, "cron panel operation unavailable");
    CRON_ACTION_ERROR.set(Some(message));
}

#[cfg(test)]
#[path = "actions_test.rs"]
mod tests;

use crate::kit::atoms::ACP_CLIENT_HANDLE;

use crate::kit::atoms::ACTIVE_SESSION_ID;

use crate::kit::atoms::BRIDGE_RESET_COUNTER;

use crate::kit::atoms::CRON_ACTION_ERROR;

use crate::kit::atoms::CRON_JOBS;

use crate::kit::atoms::CRON_PROJECTION;
