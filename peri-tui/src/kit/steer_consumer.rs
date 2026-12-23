use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use peri_acp::transport::types::AcpError;
use peri_acp_types::session::{
    DispatchUserInputsRequest, EnqueueUserInputRequest, SESSION_INPUT_CLOSING_REASON,
    TakeBackUserInputRequest,
};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

use super::atoms;
use super::steer_state::{STEERS, SteerCommand, SteerCommandKind};
use crate::acp_client::AcpTuiClient;

const RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
/// 会话冲突码；只有同时携带 [`SESSION_INPUT_CLOSING_REASON`] 才是关闭导致的确定拒绝。
const SESSION_CLOSING_CODE: i64 = -32010;
/// 准备阶段期限：会话创建包含工作区发现与服务端准入，比回执预算宽松。
///
/// 两个阶段不共用期限：准备慢于回执预算时输入尚未发出，
/// 按回执结论收尾会把「还没来得及发送」说成输入未被接收。
const PREPARE_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const FAILURE_NOTICE_DURATION: Duration = Duration::from_secs(6);

/// 失败发生的阶段：会话没准备好与输入未被受理，对用户是不同的结论。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SteerStage {
    Prepare,
    Admit,
}

/// 一次准入尝试的结果。
///
/// `AlreadySettled` 表示命令已不在本地待结算账本中（被致命失败结算、
/// 会话重置或实例 generation 变化），consumer 不得把它当作发送成功，
/// 也不得重试或更换身份。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdmitOutcome {
    Submitted,
    AlreadySettled,
}

/// 用户输入链路的失败，附带失败阶段。
#[derive(Debug)]
struct SteerFailure {
    error: AcpError,
    stage: SteerStage,
}

impl From<AcpError> for SteerFailure {
    fn from(error: AcpError) -> Self {
        Self {
            error,
            stage: SteerStage::Admit,
        }
    }
}

pub(crate) fn spawn_steer_consumer(
    client: AcpTuiClient,
    mut receiver: UnboundedReceiver<SteerCommand>,
    cwd: String,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut retries: VecDeque<SteerCommand> = VecDeque::new();
        let mut warned = HashSet::new();
        let mut refresh_tasks = tokio::task::JoinSet::new();
        let mut retry_tick = peri_time::interval(RECONCILE_INTERVAL);
        retry_tick.set_missed_tick_behavior(peri_time::MissedTickBehavior::Delay);
        'commands: loop {
            let mut command = tokio::select! {
                _ = shutdown.cancelled() => break,
                result = refresh_tasks.join_next(), if !refresh_tasks.is_empty() => {
                    if let Some(Err(error)) = result {
                        tracing::error!(%error, "user input refresh task failed");
                    }
                    continue;
                },
                _ = retry_tick.tick() => {
                    let Some(command) = retries.pop_front().or_else(refresh_command) else {
                        continue;
                    };
                    command
                },
                command = receiver.recv() => match command {
                    Some(command) => command,
                    None => break,
                },
            };
            if let Some(wait) = STEERS.state().write().take_queue_wait(&command) {
                tracing::debug!(command_id = %command.command_id, stage = "queue", elapsed_ms = wait.as_millis() as u64, "user input timing");
            }
            if matches!(command.kind, SteerCommandKind::Refresh) {
                if refresh_tasks.is_empty() {
                    let refresh_client = client.clone();
                    let refresh_cwd = cwd.clone();
                    refresh_tasks.spawn(async move {
                        if let Err(failure) =
                            execute(&refresh_client, &mut command, &refresh_cwd).await
                        {
                            tracing::warn!(error = %failure.error, "user input refresh failed");
                        }
                    });
                }
                continue;
            }
            let mut next = Some(command);
            while let Some(mut command) = next.take() {
                let result = tokio::select! {
                    _ = shutdown.cancelled() => break 'commands,
                    result = execute(&client, &mut command, &cwd) => result,
                };
                next = match result {
                    Ok(AdmitOutcome::Submitted) => {
                        // 主提交（Enter/点击发送）立即跟进发送选择，不等下一次
                        // 工具边界；服务端按 loop 阶段决定打断模型还是只放行 MQ。
                        STEERS.state().write().begin_auto_dispatch(&command)
                    }
                    Ok(AdmitOutcome::AlreadySettled) => {
                        // 命令已被致命失败或会话边界结算：不重发、不提示成功，
                        // 完整输入仍保留在 recovered/unsettled 中。
                        tracing::debug!(command_id = %command.command_id, "user input command already settled");
                        None
                    }
                    Err(failure) => {
                        let SteerFailure { error, stage } = failure;
                        let rejected = reject_command(&mut command, &error);
                        if let Some(snapshot) = error
                            .data
                            .as_ref()
                            .and_then(|data| data.get("snapshot"))
                            .and_then(|value| serde_json::from_value(value.clone()).ok())
                        {
                            STEERS
                                .state()
                                .write()
                                .accept_snapshot(snapshot, command.epoch, false);
                        }
                        tracing::warn!(code = error.code, stage = ?stage, command_id = %command.command_id, "user input command failed");
                        // 自动发送选择失败时入队已经成功、输入仍在待发送区，
                        // 不能提示“输入未被接收”；用户可继续用 ↑ 重试。
                        if !matches!(command.kind, SteerCommandKind::Refresh)
                            && !command.auto_dispatch
                            && warned.insert(command.command_id.clone())
                        {
                            atoms::NOTIFICATION.set(Some(atoms::Notification {
                                message: failure_notice(stage, rejected, &error),
                                until: peri_time::monotonic_now() + FAILURE_NOTICE_DURATION,
                            }));
                        }
                        if !rejected && atoms::BRIDGE_RESET_COUNTER.get() == command.epoch {
                            retries.push_back(command);
                        }
                        None
                    }
                };
            }
        }
    })
}

/// 失败提示文案。
///
/// 会话未能建立的失败发生在输入受理之前，服务端已给出原因：提示必须复述该原因，
/// 不能沿用「输入未被接收」这一结论——用户据此无法判断是输入被拒还是环境不可用。
/// 准入被拒同样复述服务端原因：存储未结清、队列已满等原因决定下一步（例如重载会话），
/// 通用的「输入未被接收」会吞掉原因，让用户反复重试也无法恢复。原因缺失时才退回通用结论。
fn failure_notice(stage: SteerStage, rejected: bool, error: &AcpError) -> String {
    if error.code == super::RECOVERY_EXECUTION_BLOCKED_CODE {
        return crate::i18n::tr_args(
            "steer-recovery-blocked",
            &[("error".into(), error.message.clone().into())],
        );
    }
    let reason = error.message.trim();
    match (stage, rejected) {
        (SteerStage::Prepare, true) => crate::i18n::tr_args(
            "steer-session-unavailable",
            &[("error".into(), error.message.clone().into())],
        ),
        (_, true) if reason.is_empty() => crate::i18n::tr("steer-input-rejected"),
        (_, true) => crate::i18n::tr_args(
            "steer-input-rejected-reason",
            &[("error".into(), reason.to_owned().into())],
        ),
        (_, false) => crate::i18n::tr("steer-input-uncertain"),
    }
}

fn refresh_command() -> Option<SteerCommand> {
    let session_id = atoms::ACTIVE_SESSION_ID.state().read().clone();
    if session_id.is_empty() || !super::steer_state::is_enabled() {
        return None;
    }
    Some(SteerCommand {
        session_id,
        epoch: atoms::BRIDGE_RESET_COUNTER.get(),
        command_id: uuid::Uuid::now_v7().to_string(),
        generation: None,
        auto_dispatch: false,
        kind: SteerCommandKind::Refresh,
    })
}

fn reject_command(command: &mut SteerCommand, error: &AcpError) -> bool {
    let not_admitted =
        matches!(command.kind, SteerCommandKind::Enqueue(_)) && command.generation.is_none();
    if not_admitted && command.session_id.is_empty() {
        let session_id = atoms::ACTIVE_SESSION_ID.state().read().clone();
        let epoch = atoms::BRIDGE_RESET_COUNTER.get();
        STEERS
            .state()
            .write()
            .rebind_initial(command, &session_id, epoch);
        command.session_id = session_id;
        command.epoch = epoch;
    }
    // 入队请求尚未发送时，会话准备失败是确定未受理；不能把原稿卡在未知回执中。
    // `-32017` 是服务端对不可执行会话的确定性拒绝，重试同一 prompt 不会成功。
    // `-32010` 只在携带稳定关闭标记时表示输入变更被确定拒绝；重载、过载等
    // 其它同码错误仍可能已经受理，继续按未知结果保留并重试。
    //
    // 以上协议码只对首次尝试成立：重试可能对应一条此前已发出、甚至已被受理的
    // 请求，超时后才命中的关闭闸门或会话缺失只能说明本次未受理，原请求结果
    // 仍未知；重试一律保持未知，等待回执解析或对账。
    let retrying = STEERS
        .state()
        .read()
        .command_was_attempted(&command.session_id, &command.command_id);
    let rejected = not_admitted
        || (!retrying
            && (matches!(error.code, -32602..=-32600)
                || error.code == super::RECOVERY_EXECUTION_BLOCKED_CODE
                || is_session_input_closing(error)));
    STEERS.state().write().reject(command, rejected);
    rejected
}

/// 服务端是否以“会话关闭”明确拒绝了本次输入变更。
///
/// 不能只看 `-32010`：同码还用于重载、过载等可能仍可恢复的冲突；必须同时核对
/// `data.reason` 稳定标记，才能判定请求确定未受理。
fn is_session_input_closing(error: &AcpError) -> bool {
    error.code == SESSION_CLOSING_CODE
        && error
            .data
            .as_ref()
            .and_then(|data| data.get("reason"))
            .and_then(serde_json::Value::as_str)
            == Some(SESSION_INPUT_CLOSING_REASON)
}

/// 一次输入投递：先准备会话，再发送请求并等待受理回执。
///
/// 两个阶段各有自己的期限——准备阶段不被回执预算提前放弃，
/// 已发出的请求也不因准备耗时被误判成未受理。
async fn execute(
    client: &AcpTuiClient,
    command: &mut SteerCommand,
    cwd: &str,
) -> Result<AdmitOutcome, SteerFailure> {
    let prepare_started = peri_time::monotonic_now();
    let prepared = prepare(client, command, cwd).await;
    tracing::debug!(command_id = %command.command_id, stage = "prepare", elapsed_ms = prepare_started.elapsed().as_millis() as u64, "user input timing");
    prepared?;
    admit(client, command).await
}

/// 准备首会话。失败发生在输入受理之前，因此有独立的阶段标记与期限。
///
/// 准备期间的可见状态由 `AcpTuiClient` 在会话建立时给出（`SESSION_PREPARING`），
/// 这里不重复投影：等待中的输入既可能自己发起建立，也可能只是在等应用启动的那次。
async fn prepare(
    client: &AcpTuiClient,
    command: &mut SteerCommand,
    cwd: &str,
) -> Result<(), SteerFailure> {
    if !command.session_id.is_empty() || !matches!(command.kind, SteerCommandKind::Enqueue(_)) {
        return Ok(());
    }
    let session_id =
        match peri_time::timeout(PREPARE_TIMEOUT, client.ensure_session(cwd, None)).await {
            Ok(Ok(session_id)) => session_id,
            Ok(Err(error)) => {
                return Err(SteerFailure {
                    error,
                    stage: SteerStage::Prepare,
                });
            }
            Err(_) => {
                return Err(SteerFailure {
                    error: AcpError::new(-32603, "session preparation timed out"),
                    stage: SteerStage::Prepare,
                });
            }
        };
    let epoch = atoms::BRIDGE_RESET_COUNTER.get();
    STEERS
        .state()
        .write()
        .rebind_initial(command, &session_id, epoch);
    command.session_id = session_id;
    command.epoch = epoch;
    Ok(())
}

/// 核对实例身份后发送请求并落定回执。
async fn admit(
    client: &AcpTuiClient,
    command: &mut SteerCommand,
) -> Result<AdmitOutcome, SteerFailure> {
    if !matches!(command.kind, SteerCommandKind::Refresh) {
        let pending_epoch = STEERS
            .state()
            .read()
            .pending_command(&command.session_id, &command.command_id)
            .map(|pending| pending.epoch);
        let Some(epoch) = pending_epoch else {
            // 已被致命失败结算或会话重置：输入完整保留在 recovered/unsettled，
            // 这里既不发送也不得返回“成功”。
            return Ok(AdmitOutcome::AlreadySettled);
        };
        command.epoch = epoch;
    }
    if atoms::ACTIVE_SESSION_ID.state().read().as_str() != command.session_id
        || atoms::BRIDGE_RESET_COUNTER.get() != command.epoch
    {
        return Err(AcpError::new(
            if command.generation.is_some() {
                -32603
            } else {
                -32602
            },
            "user input session changed before admission",
        )
        .into());
    }
    let cached_generation = STEERS
        .state()
        .read()
        .snapshot(&command.session_id, command.epoch)
        .map(|snapshot| snapshot.generation.clone());
    let current_generation = match cached_generation {
        Some(generation) if !matches!(command.kind, SteerCommandKind::Refresh) => generation,
        _ => {
            let snapshot = client.user_input_snapshot(&command.session_id).await?;
            let generation = snapshot.generation.clone();
            if atoms::ACTIVE_SESSION_ID.state().read().as_str() != command.session_id
                || atoms::BRIDGE_RESET_COUNTER.get() != command.epoch
            {
                return Err(
                    AcpError::new(-32602, "user input session changed during snapshot").into(),
                );
            }
            super::steer_state::establish_session_snapshot(snapshot);
            generation
        }
    };
    if command
        .generation
        .as_ref()
        .is_some_and(|generation| generation != &current_generation)
    {
        // 旧重试可能仍在 consumer 内；实例改变后保留未知结果，不重投或恢复重复稿。
        return Ok(AdmitOutcome::AlreadySettled);
    }
    // 本次 admission 之前已绑定 generation：这是一次可能已发出的重试，
    // 本地闸门拒绝不能证明原请求未被服务端受理。
    let retrying_bound_generation = command.generation.is_some();
    let generation = command.generation.get_or_insert(current_generation).clone();
    if !matches!(command.kind, SteerCommandKind::Refresh)
        && !STEERS.state().write().bind_command_generation(command)
    {
        // 快照读取后命令被致命失败结算：此时恢复稿与请求发送不能同时成立。
        // 已结算命令不得再发出，也不能当作成功。
        return Ok(AdmitOutcome::AlreadySettled);
    }
    if let SteerCommandKind::Enqueue(input) = &command.kind
        && !input.plugin_selections.is_empty()
        && !client.supports_plugin_selections()
    {
        // 发送前拒绝而不是先发后失败：旧 Host 的 deny_unknown_fields 会拒绝整个
        // 入队；首次尝试按确定未受理恢复草稿。已绑定 generation 的重试只能拒绝
        // 本次发送，原请求可能已被受理，结果必须保持未知。
        return Err(AcpError::new(
            if retrying_bound_generation {
                -32603
            } else {
                -32602
            },
            "server does not support plugin selections in queued input",
        )
        .into());
    }
    let receipt = match &command.kind {
        SteerCommandKind::Refresh => return Ok(AdmitOutcome::Submitted),
        SteerCommandKind::Enqueue(input) => {
            client
                .enqueue_user_input(&EnqueueUserInputRequest {
                    session_id: command.session_id.clone(),
                    generation,
                    command_id: command.command_id.clone(),
                    input_id: input.input_id.clone(),
                    content: input.content.clone(),
                    original_draft: input.original_draft.clone(),
                    plugin_selections: input.plugin_selections.clone(),
                })
                .await?
        }
        SteerCommandKind::Dispatch(ids) => {
            client
                .dispatch_user_inputs(&DispatchUserInputsRequest {
                    session_id: command.session_id.clone(),
                    generation,
                    command_id: command.command_id.clone(),
                    input_ids: ids.clone(),
                })
                .await?
        }
        SteerCommandKind::TakeBack { id, .. } => {
            client
                .take_back_user_input(&TakeBackUserInputRequest {
                    session_id: command.session_id.clone(),
                    generation,
                    command_id: command.command_id.clone(),
                    input_id: id.clone(),
                })
                .await?
        }
    };
    if atoms::ACTIVE_SESSION_ID.state().read().as_str() != command.session_id
        || atoms::BRIDGE_RESET_COUNTER.get() != command.epoch
    {
        return Err(AcpError::new(-32603, "user input session changed during receipt").into());
    }
    let quest_mode = {
        let atom = STEERS.state();
        let mut state = atom.write();
        let mode = state.take_quest_mode(&command.command_id);
        state.settle(command, receipt);
        mode
    };
    if let Some(mode) = quest_mode {
        crate::kit::quest::record_request_mode(&mode, &command.session_id);
    }
    Ok(AdmitOutcome::Submitted)
}

#[cfg(test)]
#[path = "steer_consumer_quest_test.rs"]
mod quest_tests;
#[cfg(test)]
#[path = "steer_consumer_test.rs"]
mod tests;

#[cfg(test)]
#[path = "steer_consumer_admission_test.rs"]
mod admission_tests;

#[cfg(test)]
#[path = "steer_consumer_preparation_test.rs"]
mod preparation_tests;
