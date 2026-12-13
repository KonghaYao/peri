//! rmcp service 适配与连接能力声明。

use std::future::Future;
use std::sync::{Arc, Weak};

// Logging 类型按 SEP-2577 已废弃，但门控回调仍需保留。
#[allow(deprecated)]
use rmcp::model::CancelledNotificationParam;
#[allow(deprecated)]
use rmcp::model::ClientCapabilities;
#[allow(deprecated)]
use rmcp::model::CustomNotification;
use rmcp::model::ElicitationCapability;
use rmcp::model::FormElicitationCapability;
#[allow(deprecated)]
use rmcp::model::Implementation;
#[allow(deprecated)]
use rmcp::model::InitializeRequestParams;
#[allow(deprecated)]
use rmcp::model::LoggingMessageNotificationParam;
#[allow(deprecated)]
use rmcp::model::ProgressNotificationParam;
#[allow(deprecated)]
use rmcp::model::TaskStatusNotificationParams;
use rmcp::model::UrlElicitationCapability;
#[allow(deprecated)]
use rmcp::model::TASKS_EXTENSION_ID;
#[allow(deprecated)]
use rmcp::service::MaybeSendFuture;
#[allow(deprecated)]
use rmcp::service::NotificationContext;
#[allow(deprecated)]
use rmcp::service::Peer;
#[allow(deprecated)]
use rmcp::service::QuitReason;
#[allow(deprecated)]
use rmcp::service::RoleClient;
#[allow(deprecated)]
use rmcp::service::RunningService;
#[allow(deprecated)]
use rmcp::ClientHandler;

use super::events::router::EventNotificationSink;
use super::events::EVENTS_EXTENSION_ID;
use super::NotificationTap;

/// Shared with the session pool until the original protocol worker has joined.
pub(crate) struct McpServiceOwner {
    service: tokio::sync::Mutex<McpServiceWrapper>,
    cancellation: parking_lot::Mutex<Option<rmcp::service::RunningServiceCancellationToken>>,
    stopped: std::sync::atomic::AtomicBool,
    // Present only between shutdown admission and close of a committed builtin.
    draining: parking_lot::Mutex<Option<Vec<rmcp::service::Subscription>>>,
}

impl McpServiceOwner {
    pub(crate) fn new(service: McpServiceWrapper) -> Self {
        let cancellation = match &service {
            McpServiceWrapper::Default(service) => Some(service.cancellation_token()),
            _ => None,
        };
        Self {
            service: tokio::sync::Mutex::new(service),
            cancellation: parking_lot::Mutex::new(cancellation),
            stopped: std::sync::atomic::AtomicBool::new(false),
            draining: Default::default(),
        }
    }

    pub(super) fn begin_pool_shutdown(&self) {
        if self.draining.lock().is_none() {
            self.begin_close();
        }
    }

    pub(crate) fn begin_close(&self) {
        if let Some(token) = self.cancellation.lock().take() {
            token.cancel();
        }
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) async fn close_with_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Option<QuitReason>, tokio::task::JoinError> {
        let mut service = self.service.lock().await;
        let subscriptions = self.draining.lock().take();
        if let Some(subscriptions) = subscriptions {
            // Subscription::drop uses try_send. Closing the rmcp worker immediately
            // can strand server-side listen handlers in its EOF drain. Await the
            // writes to the local transport, never an unbounded peer response.
            let cancel =
                futures::future::join_all(subscriptions.into_iter().map(|mut sub| async move {
                    if let Err(error) = sub.cancel().await {
                        tracing::debug!(%error, "builtin MCP subscription already closed");
                    }
                }));
            if peri_time::timeout(
                timeout.min(super::super::builtin::runtime::BUILTIN_CONVERGE_TIMEOUT),
                cancel,
            )
            .await
            .is_err()
            {
                tracing::warn!("builtin MCP subscription cancellation timed out");
            }
        }
        self.begin_close();
        if self.is_stopped() {
            return Ok(Some(QuitReason::Closed));
        }
        let result = service.close_with_timeout(timeout).await;
        if matches!(result, Ok(Some(_))) {
            self.stopped
                .store(true, std::sync::atomic::Ordering::Release);
        }
        result
    }
}

impl Drop for McpServiceOwner {
    fn drop(&mut self) {
        self.begin_close();
    }
}

/// rmcp client handler：除连接能力声明外，把非订阅通知汇入 [`NotificationTap`]。
///
/// 回调运行在连接内串行的 service loop 上：tap 只做同步入缓冲，任何 await 都会
/// 阻塞该连接的全部请求。未装配 tap（ACP 声明 / 测试直连）时仅留 debug。
///
/// events 通知（`notifications/events/*`）先交给 [`EventNotificationSink`]：它是
/// 长请求 `events/stream` 的唯一送达路径，被消费后不得再生成通知诊断。
pub(crate) struct PeriClientHandler {
    info: InitializeRequestParams,
    tap: Option<Arc<NotificationTap>>,
    events: Option<Arc<EventNotificationSink>>,
}

impl PeriClientHandler {
    pub(crate) fn new(
        info: InitializeRequestParams,
        tap: Option<Arc<NotificationTap>>,
        events: Option<Arc<EventNotificationSink>>,
    ) -> Self {
        Self { info, tap, events }
    }
}

impl ClientHandler for PeriClientHandler {
    fn get_info(&self) -> InitializeRequestParams {
        self.info.clone()
    }

    fn on_cancelled(
        &self,
        params: CancelledNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        tracing::debug!(
            request_id = ?params.request_id,
            reason = ?params.reason,
            "MCP 取消通知（不进入缓冲）"
        );
        std::future::ready(())
    }

    fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        tracing::trace!(
            progress = ?params.progress,
            total = ?params.total,
            "MCP 进度通知（不进入缓冲）"
        );
        std::future::ready(())
    }

    fn on_task_status(
        &self,
        params: TaskStatusNotificationParams,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        tracing::debug!(task = ?params.task, "MCP 任务状态通知（不进入缓冲）");
        std::future::ready(())
    }

    #[allow(deprecated)]
    fn on_logging_message(
        &self,
        params: LoggingMessageNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        match &self.tap {
            Some(tap) => tap.on_logging_message(params),
            None => tracing::debug!(
                level = ?params.level,
                logger = ?params.logger,
                "MCP 日志通知丢弃：连接未装配通知 sink"
            ),
        }
        std::future::ready(())
    }

    /// 非订阅通知统一交给 tap；2026-07-28 的 elicitation 不再有独立的
    /// server → client 完成通知通道。
    ///
    /// events 面先走路由：`events/stream` 的通知必须回到它自己的流任务，且
    /// `active` / `heartbeat` 属于协议控制帧，不应进入通知诊断缓冲。
    fn on_custom_notification(
        &self,
        notification: CustomNotification,
        context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + MaybeSendFuture + '_ {
        // rmcp 的通知上下文先换出 extensions 再换 meta，`context.meta` 因而是空对象；
        // 真实 `_meta`（含 subscriptionId）只保留在 `context.extensions` 的 typed 值里。
        let subscription_id = context
            .extensions
            .get::<rmcp::model::NotificationMetaObject>()
            .and_then(rmcp::model::NotificationMetaObject::subscription_id);
        let routed = self.events.as_ref().is_some_and(|sink| {
            sink.route(
                &notification.method,
                notification.params.as_ref(),
                subscription_id,
            )
        });
        if routed {
            return std::future::ready(());
        }
        match &self.tap {
            Some(tap) => tap.on_custom_notification(notification),
            None => tracing::debug!(
                method = %notification.method,
                "MCP 自定义通知丢弃：连接未装配通知 sink"
            ),
        }
        std::future::ready(())
    }
}

/// Wrapper for RunningService and its close lifecycle
pub(crate) enum McpServiceWrapper {
    Default(RunningService<RoleClient, PeriClientHandler>),
    Closing(tokio::task::JoinHandle<Result<QuitReason, tokio::task::JoinError>>),
    Closed,
    Shared(McpServiceHandle),
    #[cfg(test)]
    Controlled(ControlledMcpService),
}

pub(crate) struct McpServiceHandle {
    owner: Arc<McpServiceOwner>,
    peer: Peer<RoleClient>,
}

impl Drop for McpServiceHandle {
    fn drop(&mut self) {
        self.owner.begin_close();
    }
}

#[cfg(test)]
pub(crate) struct ControlledMcpService {
    entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: Arc<tokio::sync::Notify>,
    close_count: Arc<std::sync::atomic::AtomicUsize>,
    completes: bool,
}

#[cfg(test)]
impl ControlledMcpService {
    pub(crate) fn new(
        entered: tokio::sync::oneshot::Sender<()>,
        release: Arc<tokio::sync::Notify>,
        close_count: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Self {
        Self {
            entered: std::sync::Mutex::new(Some(entered)),
            release,
            close_count,
            completes: true,
        }
    }

    pub(crate) fn timing_out(close_count: Arc<std::sync::atomic::AtomicUsize>) -> Self {
        let (entered, _entered_rx) = tokio::sync::oneshot::channel();
        Self {
            entered: std::sync::Mutex::new(Some(entered)),
            release: Arc::new(tokio::sync::Notify::new()),
            close_count,
            completes: false,
        }
    }

    async fn close(&mut self) -> Result<Option<QuitReason>, tokio::task::JoinError> {
        self.close_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(entered) = self
            .entered
            .lock()
            .expect("controlled service poisoned")
            .take()
        {
            let _ = entered.send(());
        }
        if self.completes {
            self.release.notified().await;
            Ok(Some(QuitReason::Closed))
        } else {
            Ok(None)
        }
    }
}

impl McpServiceWrapper {
    pub(super) fn defer_builtin_close(&self) {
        if let Self::Shared(handle) = self {
            handle.owner.draining.lock().get_or_insert_default();
        }
    }

    pub(super) fn subscription_owner(&self) -> Weak<McpServiceOwner> {
        match self {
            Self::Shared(handle) => Arc::downgrade(&handle.owner),
            _ => Weak::new(),
        }
    }

    pub(crate) fn shared(owner: Arc<McpServiceOwner>, peer: Peer<RoleClient>) -> Self {
        Self::Shared(McpServiceHandle { owner, peer })
    }

    pub async fn close_with_timeout(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<Option<QuitReason>, tokio::task::JoinError> {
        // rmcp's timed close consumes its internal join handle before awaiting it.
        // Keep our own worker handle across timeout/cancellation so retry still waits
        // for the original protocol service and transport cleanup.
        if matches!(self, Self::Default(_)) {
            let service = std::mem::replace(self, Self::Closed);
            *self = Self::Closing(tokio::spawn(async move {
                match service {
                    Self::Default(service) => service.cancel().await,
                    _ => unreachable!(),
                }
            }));
        }
        match self {
            Self::Closing(handle) => match peri_time::timeout(timeout, handle).await {
                Ok(result) => {
                    *self = Self::Closed;
                    match result {
                        Ok(result) => result.map(Some),
                        Err(error) => Err(error),
                    }
                }
                Err(_) => Ok(None),
            },
            Self::Closed => Ok(Some(QuitReason::Closed)),
            Self::Shared(service) => Box::pin(service.owner.close_with_timeout(timeout)).await,
            Self::Default(_) => unreachable!(),
            #[cfg(test)]
            McpServiceWrapper::Controlled(svc) => svc.close().await,
        }
    }

    #[must_use]
    pub fn peer(&self) -> &Peer<RoleClient> {
        match self {
            McpServiceWrapper::Default(svc) => svc.peer(),
            McpServiceWrapper::Shared(service) => &service.peer,
            McpServiceWrapper::Closing(_) | McpServiceWrapper::Closed => {
                panic!("closing service has no active protocol peer")
            }
            #[cfg(test)]
            McpServiceWrapper::Controlled(_) => {
                panic!("controlled test service has no protocol peer")
            }
        }
    }

    /// 当前代的 peer（关闭中 / 已关闭 / 测试替身返回 `None`，不 panic）。
    ///
    /// events 循环在重试与重连路径上需要「连接可能已换代」的只读探测；这条路径
    /// 不该把「连接已关闭」升级成 panic。
    #[must_use]
    pub fn try_peer(&self) -> Option<&Peer<RoleClient>> {
        match self {
            McpServiceWrapper::Default(svc) => Some(svc.peer()),
            McpServiceWrapper::Shared(service) => Some(&service.peer),
            McpServiceWrapper::Closing(_) | McpServiceWrapper::Closed => None,
            #[cfg(test)]
            McpServiceWrapper::Controlled(_) => None,
        }
    }
}

pub(crate) const SERVER_CACHE_VERSION_EXTENSION: &str = "io.mcpp/server-cache-version";

/// 连接初始化能力：EL 只在 2026-07-28 的**单次请求**边界按需声明，
/// 旧 initialize 包不得携带 elicitation（也不得对不支持的版本虚报）。
fn base_client_capabilities(
    profile: &crate::mcp::apps::McpCapabilityProfile,
) -> ClientCapabilities {
    let mut extensions = std::collections::BTreeMap::from([(
        SERVER_CACHE_VERSION_EXTENSION.to_string(),
        serde_json::Map::new(),
    )]);
    if let Some(extension) = profile.ui_extension() {
        extensions.insert(crate::mcp::apps::MCP_UI_EXTENSION.to_string(), extension);
    }
    extensions.insert(TASKS_EXTENSION_ID.to_string(), serde_json::Map::new());
    // Events 扩展（SEP-3415 Beta）：规范允许客户端在每请求 `_meta` 里以空对象声明。
    // 声明本身不触发任何 server 行为；是否发 `events/*` 完全由配置 + 门控决定，
    // 因此这里与 `TASKS_EXTENSION_ID` 一样无条件携带，避免把 per-server 配置
    // 塞进 pool 级 capability profile。
    extensions.insert(EVENTS_EXTENSION_ID.to_string(), serde_json::Map::new());
    let mut capabilities = ClientCapabilities::default();
    capabilities.extensions = Some(extensions);
    capabilities
}

pub(crate) fn mcpp_client_info_for_profile(
    profile: &crate::mcp::apps::McpCapabilityProfile,
) -> InitializeRequestParams {
    InitializeRequestParams::new(
        base_client_capabilities(profile),
        Implementation::from_build_env(),
    )
}

/// 2026-07-28 `tools/call` 的单次请求能力声明。
///
/// 只有本次调用存在可用交互入口时才声明 Form + URL；不支持
/// `schemaValidation`，不得虚报。未注入时调用方不覆盖共享 `_meta`。
pub(crate) fn client_capabilities_for_call(
    profile: &crate::mcp::apps::McpCapabilityProfile,
) -> ClientCapabilities {
    let mut capabilities = base_client_capabilities(profile);
    capabilities.elicitation = Some(
        ElicitationCapability::new()
            .with_form(FormElicitationCapability::new())
            .with_url(UrlElicitationCapability::new()),
    );
    capabilities
}

pub(crate) fn peer_cache_version(peer: &Peer<RoleClient>) -> Option<String> {
    peer.peer_info()?
        .capabilities
        .extensions
        .as_ref()?
        .get(SERVER_CACHE_VERSION_EXTENSION)?
        .get("cacheVersion")?
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// SEP-2640 Skills 扩展标识（capabilities.extensions 键）。
///
/// W4b：常量的单一事实源在契约层（provider 侧在同一键上声明能力），本处只做
/// 别名，避免两侧各写一份字符串而静默漂移。
pub(crate) const SKILLS_EXTENSION_ID: &str = peri_acp_types::skills::SKILLS_EXTENSION_ID;

/// 检测 peer 的 server capabilities 是否声明 Skills 扩展（SEP-2640）。
///
/// 仅凭 scheme 不得判定资源为技能（规范 MUST NOT），扩展声明是规范路径的
/// 唯一门闩；未声明时调用 `skills/list` 属于对不支持方法的盲调。
pub(crate) fn peer_declares_skills(peer: &Peer<RoleClient>) -> bool {
    peer.peer_info()
        .map(|info| {
            info.capabilities
                .extensions
                .as_ref()
                .map(|ext| ext.contains_key(SKILLS_EXTENSION_ID))
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

#[cfg(test)]
#[path = "service_test.rs"]
mod tests;

/// An aborted subscription task can hand its live stream back to the owner of
/// the exact connection generation. Normal drops retain rmcp's default behavior.
pub(super) struct OwnedSubscription {
    stream: Option<rmcp::service::Subscription>,
    owner: Weak<McpServiceOwner>,
}

impl OwnedSubscription {
    pub(super) fn new(stream: rmcp::service::Subscription, owner: Weak<McpServiceOwner>) -> Self {
        Self {
            stream: Some(stream),
            owner,
        }
    }

    pub(super) fn stream(&mut self) -> &mut rmcp::service::Subscription {
        self.stream
            .as_mut()
            .expect("subscription is moved only in Drop")
    }
}

impl Drop for OwnedSubscription {
    fn drop(&mut self) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        if let Some(subscriptions) = owner.draining.lock().as_mut() {
            if let Some(stream) = self.stream.take() {
                subscriptions.push(stream);
            }
        };
    }
}
