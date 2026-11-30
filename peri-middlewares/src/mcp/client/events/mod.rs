//! MCP Events 扩展（`io.modelcontextprotocol/events`，SEP-3415 Beta）客户端。
//!
//! 目录结构：
//! - [`protocol`]：方法 / 通知常量、wire 类型与形状解析（rmcp 无 events 类型）；
//! - [`state`]：cursor + `eventId` 去重环的跨进程持久化；
//! - [`poll`] / [`stream`]：两条投递循环（互斥，由配置选择）；
//! - [`router`]：`notifications/events/*` 按 `subscriptionId` 分发；
//! - [`delivery`]：事件 / 缺口 / 跳过 → canonical reminder 的投递契约。
//!
//! **门控**（规范 MUST NOT：未声明扩展的 server 上不得发 `events/*`）：
//! 配置非空 → builtin 关闭门 → 传输为 stdio / builtin（Streamable HTTP 缺少
//! 规范要求的 `Mcp-Name` 头，v1 直接跳过）→ 协商版本 ≥ 2026-07-28 →
//! server 在 `capabilities.extensions` 声明本扩展。任一门不通过都**不发任何**
//! `events/*` 请求，只记一条诊断（连接本身不受影响）。
//!
//! v1 非目标：webhook（`events/subscribe`，需要入站 HTTPS 端点与签名校验）、
//! `eventsListChanged` 动态刷新（需要给 rmcp 的 `SubscriptionFilter` 加字段）、
//! Streamable HTTP 上的 events（需要 rmcp 为 `events/*` 发 `Mcp-Name`）。

pub(crate) mod delivery;
pub(crate) mod poll;
pub(crate) mod protocol;
pub(crate) mod router;
pub(crate) mod state;
pub(crate) mod stream;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use peri_acp_types::mcp::McpNotificationMessageKind;
use peri_acp_types::plugin::{
    McpEventDelivery, McpEventSubscriptionConfig, McpEventsConfig, McpServerConfig,
};
use peri_acp_types::session::MessageKind;
use rmcp::model::{ClientRequest, CustomRequest, ProtocolVersion, ServerResult};
use rmcp::service::{Peer, PeerRequestOptions, RoleClient};
use serde_json::{json, Value};

use super::McpClientPool;
use crate::mcp::task_scope::McpTaskKey;
use crate::mcp::transport::TransportKind;
use crate::mcp::McpTaskSpawner;

pub(crate) use protocol::EVENTS_EXTENSION_ID;
pub(crate) use router::EventNotificationRouter;
pub(crate) use state::{EventStateKey, McpEventStateStore};

use super::McpServiceWrapper;

/// `events/stream` 取消的写出窗口：路由清空后流任务经 `Stopped` 分支显式发
/// `notifications/cancelled`，需要一小段时间真正进入传输层，之后才 abort。
const STREAM_CANCEL_GRACE: Duration = Duration::from_millis(50);

impl McpClientPool {
    /// 收口某 server 的全部事件订阅（生命周期停止点与重连前调用）。
    ///
    /// 顺序：先清通知路由（`events/stream` 任务若已观察到接收端关闭，会走 `Stopped`
    /// 分支显式取消长请求），再 abort 剩余任务（`poll` 循环在 sleep 中没有可取消的
    /// 挂起请求，只有 abort 能保证停止）。连接本身随后由调用方关闭，server 侧通过
    /// 传输 EOF 观察结束。
    pub(crate) async fn stop_events(&self, server: &str) {
        let had_streams = self.events_router.clear_server(server);
        self.event_catalogs.write().remove(server);
        if had_streams {
            // drop 不会发 `notifications/cancelled`：给推送任务一个有界窗口显式取消，
            // 避免 abort 抢在取消写出之前（长请求会留在 server 侧直到传输关闭）。
            peri_time::sleep(STREAM_CANCEL_GRACE).await;
        }
        self.task_spawner
            .stop_server_event_subscriptions(server)
            .await;
    }
}

/// 单次 `events/poll` 请求的时限（含 server 端排队）。
pub(crate) const EVENT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// `events/list` 单页时限：慢 server 只让发现失败，不阻塞连接。
const LIST_PAGE_TIMEOUT: Duration = Duration::from_secs(5);
/// `events/list` 最多翻页数。
const MAX_LIST_PAGES: usize = 8;
/// 单连接最多登记的事件类型数。
const MAX_EVENT_TYPES: usize = 512;
/// 连续重试上限（poll 失败 / 推送断流共用）。
pub(crate) const MAX_RETRIES: usize = 5;
/// 退避基准（1s/2s/4s/…）。
pub(crate) const RETRY_BASE: Duration = Duration::from_secs(1);
/// 退避上限。
pub(crate) const RETRY_CAP: Duration = Duration::from_secs(30);

/// `events/list` 的发现结果（按 server 落在 pool 里，供诊断与后续重放）。
#[derive(Debug, Clone, Default)]
pub(crate) struct EventCatalog {
    pub(crate) events: HashMap<String, protocol::EventDescriptor>,
}

impl EventCatalog {
    pub(crate) fn descriptor(&self, name: &str) -> Option<&protocol::EventDescriptor> {
        self.events.get(name)
    }
}

/// 门控失败 / 发现失败的固定原因码（写进诊断，不含 server 自由文本）。
pub(crate) const SKIP_TRANSPORT_UNSUPPORTED: &str = "transport_unsupported";
/// builtin 实例在关闭集内（与 `subscriptions/listen` 同一门）。
pub(crate) const SKIP_BUILTIN_CLOSED: &str = "builtin_closed";
pub(crate) const SKIP_PROTOCOL_TOO_OLD: &str = "protocol_too_old";
pub(crate) const SKIP_NOT_ADVERTISED: &str = "not_advertised";
pub(crate) const SKIP_LIST_FAILED: &str = "list_failed";
pub(crate) const SKIP_UNKNOWN_EVENT: &str = "unknown_event";
pub(crate) const SKIP_DELIVERY_NOT_OFFERED: &str = "delivery_not_offered";
pub(crate) const SKIP_INVALID_SCHEMA: &str = "invalid_input_schema";
pub(crate) const SKIP_ARGUMENTS_NOT_OBJECT: &str = "arguments_not_object";
pub(crate) const SKIP_UNKNOWN_ARGUMENT: &str = "unknown_argument";

/// 连续退避的第 `attempt` 次等待（1s/2s/4s/…，上限 [`RETRY_CAP`]）。
pub(crate) fn retry_delay(attempt: usize) -> Duration {
    let exponent = attempt.saturating_sub(1).min(16) as u32;
    RETRY_BASE.saturating_mul(1u32 << exponent).min(RETRY_CAP)
}

/// 0..`bound` 毫秒的抖动（无额外依赖：用随机哈希器扰动当前纳秒时间）。
pub(crate) fn jitter_ms(bound: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    if bound == 0 {
        return 0;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.subsec_nanos() as u64)
        .unwrap_or_default();
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(nanos);
    hasher.finish() % bound
}

/// 当前代的 peer（连接关闭 / 关闭中返回 `None`，不 panic）。
pub(crate) fn current_peer(pool: &McpClientPool, server: &str) -> Option<Peer<RoleClient>> {
    let services = pool.services.lock();
    services
        .get(server)
        .and_then(|service| service.try_peer())
        .cloned()
}

/// `ServerResult` → 原始 JSON 载荷。
///
/// events 结果在 rmcp 的 untagged `ServerResult` 里可能落到 `CustomResult`，也可能
/// 被某个类型化变体吞掉（同 `skills/list` 的既有教训），两条路径都要能取出原文。
/// 类型化变体经 serde 还原时可能丢掉 `resultType`，但规范把「缺失」按 `complete`
/// 处理，结构校验仍能拦住真正的形状错误。
pub(crate) fn custom_result_payload(result: ServerResult) -> Option<Value> {
    match result {
        ServerResult::CustomResult(custom) => Some(custom.0),
        other => serde_json::to_value(other).ok(),
    }
}

/// 连接级门控：任何一条不通过都**不发** `events/*` 请求（返回固定原因码）。
///
/// 顺序即规范顺序：builtin 关闭门 → 传输 → 协商版本 → server 能力声明。
/// 纯函数：不读连接、不发请求，便于逐条覆盖「MUST NOT 越界」。
pub(super) fn gate_reason(
    subscription_allowed: bool,
    kind: TransportKind,
    version: Option<&ProtocolVersion>,
    advertised: bool,
) -> Option<&'static str> {
    if !subscription_allowed {
        return Some(SKIP_BUILTIN_CLOSED);
    }
    // Streamable HTTP 上规范要求 `Mcp-Name` / `Mcp-Param-*`，vendored rmcp 不会为
    // `events/*` 发这些头：v1 直接跳过，不做半支持（避免 400 与不可解释的缺口）。
    if matches!(kind, TransportKind::Http) {
        return Some(SKIP_TRANSPORT_UNSUPPORTED);
    }
    if version.is_none_or(|version| *version < ProtocolVersion::V_2026_07_28) {
        return Some(SKIP_PROTOCOL_TOO_OLD);
    }
    if !advertised {
        return Some(SKIP_NOT_ADVERTISED);
    }
    None
}

/// 连接建立后装配 events（initialize / reconnect 共用）。
///
/// 门控顺序即规范顺序：任何一步不通过都**不发** `events/*` 请求。
pub(crate) async fn setup_events(
    pool: &Arc<McpClientPool>,
    service: &McpServiceWrapper,
    server: &str,
    config: &McpEventsConfig,
    kind: TransportKind,
) {
    if config.is_empty() {
        return;
    }
    // 连接已在收口（Closing / Closed）时不装配任何订阅：没有可发请求的 peer。
    let Some(peer) = service.try_peer().cloned() else {
        tracing::debug!(server, "连接正在关闭，跳过 MCP events 订阅装配");
        return;
    };
    let info = peer.peer_info();
    let advertised = info.as_ref().is_some_and(|info| {
        info.capabilities
            .extensions
            .as_ref()
            .is_some_and(|extensions| extensions.contains_key(EVENTS_EXTENSION_ID))
    });
    if let Some(reason) = gate_reason(
        pool.subscription_allowed(server),
        kind,
        info.as_ref().map(|info| &info.protocol_version),
        advertised,
    ) {
        skip(pool, server, None, reason).await;
        return;
    }
    // 先收口上一代任务：重连可能重复调用，任务必须只绑定当前连接。
    pool.stop_events(server).await;
    let catalog = match discover_catalog(&peer, server).await {
        Ok(catalog) => catalog,
        Err(reason) => {
            skip(pool, server, None, reason).await;
            return;
        }
    };
    let fingerprint = transport_fingerprint(pool, server);
    // 先把可装配的订阅整理成纯数据：静态核对失败只发诊断，不影响其他订阅。
    let mut prepared = Vec::new();
    for subscription in &config.subscriptions {
        if let Err(reason) = prepare_subscription(&catalog, subscription) {
            skip(pool, server, Some(&subscription.name), reason).await;
            continue;
        }
        let state_key = EventStateKey::new(
            server,
            &fingerprint,
            &subscription.name,
            subscription.arguments.as_ref(),
        );
        let arguments = subscription.arguments.clone().unwrap_or_else(|| json!({}));
        let kind = message_kind(subscription.kind);
        let delivery = match subscription.delivery {
            McpEventDelivery::Poll => PreparedDelivery::Poll(poll::PollLoop {
                server: server.to_string(),
                event: subscription.name.clone(),
                arguments,
                max_events: subscription.max_events.unwrap_or(poll::DEFAULT_MAX_EVENTS),
                min_poll_interval_ms: subscription
                    .min_poll_interval_ms
                    .unwrap_or(poll::DEFAULT_POLL_FLOOR_MS),
                max_age_ms: Some(subscription.max_age_ms.unwrap_or(poll::DEFAULT_MAX_AGE_MS)),
                kind,
                state_key,
            }),
            McpEventDelivery::Stream => PreparedDelivery::Stream(stream::StreamLoop {
                server: server.to_string(),
                event: subscription.name.clone(),
                arguments,
                max_age_ms: Some(subscription.max_age_ms.unwrap_or(poll::DEFAULT_MAX_AGE_MS)),
                kind,
                state_key,
            }),
        };
        prepared.push(PreparedSubscription {
            key: McpTaskKey::EventSubscription {
                server: server.to_string(),
                name: subscription.name.clone(),
            },
            event: subscription.name.clone(),
            delivery,
        });
    }
    // 目录写入与任务启动必须与 stopped 检查处于**同一准入步骤**：
    // `remove_server` / `close_server_connection` 在 `lifecycle_registration`
    // 下置 stopped 并在之后调用 `stop_events`。这里持同一把锁写目录、起任务：
    // 若停止先完成则看到 stopped 直接放弃；若注册先完成则随后的 `stop_events`
    // 收口本代任务，晚到的注册不会「复活」已移除的 server。
    let admitted = {
        let _admission = pool.lifecycle_registration.lock();
        if !pool.is_open() || pool.server_slot(server).stopped.load(Ordering::Acquire) {
            false
        } else {
            pool.event_catalogs
                .write()
                .insert(server.to_string(), catalog);
            for prepared in prepared {
                let PreparedSubscription {
                    key,
                    event,
                    delivery,
                } = prepared;
                let spawner: McpTaskSpawner = pool.task_spawner.clone();
                let task_pool = Arc::clone(pool);
                // 每条任务持各自的 peer 克隆：重连换代后由 `current_peer` 重新取。
                let task_peer = peer.clone();
                let spawned = match delivery {
                    PreparedDelivery::Poll(loop_config) => spawner.spawn(key, async move {
                        poll::run(task_pool, loop_config, task_peer).await
                    }),
                    PreparedDelivery::Stream(loop_config) => spawner.spawn(key, async move {
                        stream::run(task_pool, loop_config, task_peer).await
                    }),
                };
                if spawned.is_err() {
                    tracing::debug!(
                        server,
                        event = %event,
                        "MCP events 任务未登记（同 key 已在运行或 owner 已关闭）"
                    );
                }
            }
            true
        }
    };
    if !admitted {
        tracing::debug!(server, "server 已被移除或禁用，跳过 MCP events 订阅登记");
    }
}

/// 已通过静态核对的订阅（准入步骤前只做纯数据准备）。
struct PreparedSubscription {
    key: McpTaskKey,
    event: String,
    delivery: PreparedDelivery,
}

/// 两条互斥投递循环的装配参数。
enum PreparedDelivery {
    Poll(poll::PollLoop),
    Stream(stream::StreamLoop),
}

pub(super) fn message_kind(declared: Option<McpNotificationMessageKind>) -> MessageKind {
    declared
        .map(MessageKind::from)
        .unwrap_or(MessageKind::Defer)
}

/// 传输指纹：按**实际选中的传输**生成（`TransportConfig` 优先 stdio），
/// 换 transport ⇒ 换状态文件（旧 cursor 不复用）。
fn transport_fingerprint(pool: &McpClientPool, server: &str) -> String {
    let configs = pool.configs.read();
    match configs.get(server) {
        Some(config) => transport_identity(config),
        None => "unknown".to_string(),
    }
}

/// 传输身份（纯函数，便于单测）。
///
/// command + argv 用 JSON 序列化编码：`["a,b"]` 与 `["a","b"]` 不再撞成同一指纹；
/// `args: None` 与 `Some(vec![])` 都序列化为 `[]`（等价）。只有没有 command 的
/// 才是真正的 HTTP（`TransportConfig` 同序选择）。
pub(super) fn transport_identity(config: &McpServerConfig) -> String {
    if let Some(command) = &config.command {
        let args = config.args.clone().unwrap_or_default();
        return format!(
            "stdio:{}",
            serde_json::to_string(&(command, args)).unwrap_or_default()
        );
    }
    match &config.url {
        Some(url) => format!("http:{url}"),
        None => "builtin".to_string(),
    }
}

/// 逐条订阅的静态核对：事件名存在、投递方式被支持、arguments 与 schema 结构相容。
pub(super) fn prepare_subscription(
    catalog: &EventCatalog,
    subscription: &McpEventSubscriptionConfig,
) -> Result<(), &'static str> {
    let Some(descriptor) = catalog.descriptor(&subscription.name) else {
        return Err(SKIP_UNKNOWN_EVENT);
    };
    if let Some(schema) = descriptor.input_schema.as_ref() {
        if crate::mcp::system_tools::validate_input_schema(schema).is_err() {
            // 结构非法的 schema 无法核对 arguments，也不应被当成可信约束使用。
            return Err(SKIP_INVALID_SCHEMA);
        }
    }
    let offered = match subscription.delivery {
        McpEventDelivery::Poll => descriptor.supports(protocol::DeliveryMode::Poll),
        McpEventDelivery::Stream => descriptor.supports(protocol::DeliveryMode::Push),
    };
    if !offered {
        return Err(SKIP_DELIVERY_NOT_OFFERED);
    }
    let Some(arguments) = subscription.arguments.as_ref() else {
        return Ok(());
    };
    check_arguments(descriptor.input_schema.as_ref(), arguments)
}

/// arguments 的**基础结构**校验（不是 JSON Schema 实例校验）。
///
/// - arguments 必须是 object；
/// - schema 明确声明 `properties` 且 `additionalProperties: false` 时，
///   不允许携带未声明的键（挡住拼写错误与注入式多余参数）。
pub(super) fn check_arguments(
    schema: Option<&Value>,
    arguments: &Value,
) -> Result<(), &'static str> {
    let Some(object) = arguments.as_object() else {
        return Err(SKIP_ARGUMENTS_NOT_OBJECT);
    };
    let Some(schema) = schema.and_then(Value::as_object) else {
        return Ok(());
    };
    let denies_additional = schema
        .get("additionalProperties")
        .and_then(Value::as_bool)
        .is_some_and(|allowed| !allowed);
    if !denies_additional {
        return Ok(());
    }
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Ok(());
    };
    if object.keys().any(|key| !properties.contains_key(key)) {
        return Err(SKIP_UNKNOWN_ARGUMENT);
    }
    Ok(())
}

/// `events/list` 分页发现（≤ 8 页、≤ 512 类型、5s/页）。
async fn discover_catalog(
    peer: &Peer<RoleClient>,
    server: &str,
) -> Result<EventCatalog, &'static str> {
    let mut catalog = EventCatalog::default();
    let mut cursor: Option<String> = None;
    for page_index in 0..MAX_LIST_PAGES {
        let mut params = serde_json::Map::new();
        if let Some(cursor) = &cursor {
            params.insert("cursor".into(), json!(cursor));
        }
        let request = ClientRequest::CustomRequest(CustomRequest::new(
            protocol::EVENTS_LIST_METHOD,
            Some(Value::Object(params)),
        ));
        // 整页共用一个时限：发送排队 + 响应都算在内（慢 server 只让发现失败）。
        let response = peri_time::timeout(LIST_PAGE_TIMEOUT, async {
            let handle = peer
                .send_request_with_option(request, PeerRequestOptions::no_options())
                .await?;
            handle.await_response().await
        })
        .await;
        let result = match response {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                tracing::warn!(
                    server,
                    page = page_index,
                    error = %error,
                    "MCP events/list 请求失败"
                );
                return Err(SKIP_LIST_FAILED);
            }
            Err(_) => {
                tracing::warn!(
                    server,
                    page = page_index,
                    timeout_secs = LIST_PAGE_TIMEOUT.as_secs(),
                    "MCP events/list 超时"
                );
                return Err(SKIP_LIST_FAILED);
            }
        };
        let Some(payload) = custom_result_payload(result) else {
            tracing::warn!(server, "MCP events/list 返回非预期结果类型");
            return Err(SKIP_LIST_FAILED);
        };
        let page = match protocol::parse_list_page(&payload) {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(
                    server,
                    reason = error.reason,
                    "MCP events/list 响应形状不符"
                );
                return Err(SKIP_LIST_FAILED);
            }
        };
        for descriptor in page.events {
            if catalog.events.len() >= MAX_EVENT_TYPES
                && !catalog.events.contains_key(&descriptor.name)
            {
                tracing::warn!(
                    server,
                    limit = MAX_EVENT_TYPES,
                    "MCP events/list 事件类型超过上限，忽略其余条目"
                );
                continue;
            }
            // 目录忠实投影 server 声明：`inputSchema` 的结构检查放到订阅装配期，
            // 这样被配置引用时能给出准确原因（`invalid_input_schema`），而不是
            // 静默变成 `unknown_event`。
            catalog.events.insert(descriptor.name.clone(), descriptor);
        }
        match page.next_cursor {
            Some(next) if !next.is_empty() => cursor = Some(next),
            _ => return Ok(catalog),
        }
    }
    tracing::warn!(
        server,
        pages = MAX_LIST_PAGES,
        "MCP events/list 翻页达到上限，按已收集目录继续"
    );
    Ok(catalog)
}

/// 记录一条跳过诊断（只进 TUI / 诊断，不唤醒模型，不发请求）。
async fn skip(pool: &Arc<McpClientPool>, server: &str, event: Option<&str>, reason: &str) {
    tracing::info!(server, event, reason, "MCP events 订阅跳过");
    let reminder = delivery::skipped_reminder(server, event, "mcp_events_skipped", reason);
    pool.broadcast_event_reminder(server, "skip", MessageKind::Info, reminder)
        .await;
}
