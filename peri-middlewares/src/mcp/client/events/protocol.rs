//! MCP Events 扩展（`io.modelcontextprotocol/events`，SEP-3415 Beta）的 wire 层。
//!
//! rmcp 3.9.0 没有 events 类型：全部请求经 [`rmcp::model::CustomRequest`] 承载，
//! 通知经 `ClientHandler::on_custom_notification` 的 `CustomNotification` 到达。
//! 本模块只做**形状解析与结构校验**（`resultType`、缺失 ≡ null、未知字段容忍），
//! 不做 instance validation，也不把 server 文本写进错误里（错误只带固定原因码）。
//!
//! 规范核对来源：`modelcontextprotocol/ext-events` 的
//! `specification/beta/events/events.mdx`（经 GitHub API 读取原文）。

use rmcp::service::ServiceError;
use serde::Deserialize;
use serde_json::Value;

/// 扩展标识（capabilities.extensions 键，客户端与 server 同名）。
pub(crate) const EVENTS_EXTENSION_ID: &str = "io.modelcontextprotocol/events";

/// 事件类型发现（可选 `{cursor}`，结果 `{resultType, events[], nextCursor?}`）。
pub(crate) const EVENTS_LIST_METHOD: &str = "events/list";
/// 轮询投递（每个请求一条订阅）。
pub(crate) const EVENTS_POLL_METHOD: &str = "events/poll";
/// 推送投递（长生命周期请求，事件经 `notifications/events/*` 到达）。
pub(crate) const EVENTS_STREAM_METHOD: &str = "events/stream";

/// 推送订阅已激活（含授予的 `heartbeatMs` 与 `truncated`）。
pub(crate) const NOTIFICATION_EVENTS_ACTIVE: &str = "notifications/events/active";
/// 单条事件（`EventOccurrence`）。
pub(crate) const NOTIFICATION_EVENTS_EVENT: &str = "notifications/events/event";
/// 心跳（`cursor` 是 server 已检查到的位置）。
pub(crate) const NOTIFICATION_EVENTS_HEARTBEAT: &str = "notifications/events/heartbeat";
/// 单条事件失败但流保持（可恢复错误）。
pub(crate) const NOTIFICATION_EVENTS_ERROR: &str = "notifications/events/error";
/// 订阅终止（与 `error` 同形，但订阅已结束）。
pub(crate) const NOTIFICATION_EVENTS_TERMINATED: &str = "notifications/events/terminated";
/// 事件类型集合变化（v1 不订阅；收到只 debug）。
pub(crate) const NOTIFICATION_EVENTS_LIST_CHANGED: &str = "notifications/events/list_changed";

/// `notifications/events/` 通知前缀（保留给本扩展）。
const EVENTS_NOTIFICATION_PREFIX: &str = "notifications/events/";

// ─── 错误码（SEP-3415 §Error Handling；rmcp 只定义了核心码）──────────────────

/// 未知事件名 / 无匹配订阅。
pub(crate) const ERROR_NOT_FOUND: i32 = -32023;
/// 主体对该事件 + 参数组合无权限（或权限被撤销）。
pub(crate) const ERROR_FORBIDDEN: i32 = -32024;
/// server 资源上限 / 配额耗尽（可退避重试）。
pub(crate) const ERROR_RESOURCE_EXHAUSTED: i32 = -32025;
/// 请求合法但能力 / 选项不受支持（例如事件类型不支持该投递方式）。
pub(crate) const ERROR_UNSUPPORTED: i32 = -32026;
/// 回调端点校验 / 可达性失败（webhook 专用；v1 不发起，仅分类用）。
pub(crate) const ERROR_CALLBACK_ENDPOINT: i32 = -32027;
/// 标准 JSON-RPC 参数错误（arguments 与 inputSchema 不符）。
pub(crate) const ERROR_INVALID_PARAMS: i32 = -32602;

/// 投递方式（规范三选一的非空子集；v1 使用 Poll / Push）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DeliveryMode {
    Poll,
    Push,
    Webhook,
}

impl DeliveryMode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "poll" => Some(Self::Poll),
            "push" => Some(Self::Push),
            "webhook" => Some(Self::Webhook),
            _ => None,
        }
    }
}

/// 一个事件类型的描述（`events/list` 的条目）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EventDescriptor {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    /// 已知投递方式的子集；未知 / 空值在解析期被丢弃（不视为致命）。
    pub(crate) delivery: Vec<DeliveryMode>,
    /// 订阅参数 schema（缺失时视为空 schema，不做 instance validation）。
    pub(crate) input_schema: Option<Value>,
    /// 载荷 schema（只保存，不用于校验 `data`）。
    pub(crate) payload_schema: Option<Value>,
}

impl EventDescriptor {
    pub(crate) fn supports(&self, mode: DeliveryMode) -> bool {
        self.delivery.contains(&mode)
    }
}

/// `events/list` 的一页。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct EventsListPage {
    pub(crate) events: Vec<EventDescriptor>,
    pub(crate) next_cursor: Option<String>,
}

/// 一条事件（`events/poll` 的 `events[]`、`notifications/events/event` 的 params）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Occurrence {
    pub(crate) event_id: String,
    pub(crate) name: String,
    pub(crate) timestamp: String,
    /// 载荷按不可信数据处理：不校验 `payloadSchema`，只限长渲染。
    pub(crate) data: Value,
    /// 缺失 ≡ `null`（不支持 replay 的事件类型恒为 `null`）。
    pub(crate) cursor: Option<String>,
}

/// `events/poll` 的一页结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PollPage {
    pub(crate) events: Vec<Occurrence>,
    /// 响应 `cursor: null` ⇒ 该类型不支持 replay，客户端不得持久化。
    pub(crate) cursor: Option<String>,
    pub(crate) truncated: bool,
    pub(crate) has_more: bool,
    pub(crate) next_poll_ms: Option<u64>,
}

/// 推送流上的控制帧（已按 `notifications/events/*` 解析）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StreamFrame {
    /// 订阅确认（也用于 mid-stream 缺口后的重新确认）。
    Active {
        cursor: Option<String>,
        truncated: bool,
        heartbeat_ms: Option<u64>,
    },
    Event(Occurrence),
    Heartbeat {
        cursor: Option<String>,
    },
    /// `notifications/events/error`：单条事件失败，流保持。
    Error {
        code: Option<i64>,
        message: String,
    },
    /// `notifications/events/terminated`：订阅结束，不重连。
    Terminated {
        code: Option<i64>,
        message: String,
    },
    ListChanged,
    /// 形状不符的事件通知（只记原因码，不记 payload）。
    Malformed {
        method: String,
        reason: &'static str,
    },
}

/// wire 解析失败（固定原因码；不携带 server 原始文本或 payload）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EventsWireError {
    pub(crate) reason: &'static str,
}

impl EventsWireError {
    pub(crate) const fn new(reason: &'static str) -> Self {
        Self { reason }
    }
}

pub(crate) const REASON_MALFORMED: &str = "malformed_payload";
pub(crate) const REASON_INCOMPLETE_RESULT: &str = "incomplete_result";
pub(crate) const REASON_EMPTY_NAME: &str = "empty_event_name";
pub(crate) const REASON_EMPTY_EVENT_ID: &str = "empty_event_id";

// ─── raw wire 形状 ────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEventsList {
    #[serde(default)]
    result_type: Option<String>,
    events: Vec<RawEventDescriptor>,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEventDescriptor {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    delivery: Vec<String>,
    #[serde(default)]
    input_schema: Option<Value>,
    #[serde(default)]
    payload_schema: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOccurrence {
    event_id: String,
    name: String,
    timestamp: String,
    data: Value,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPollResult {
    #[serde(default)]
    result_type: Option<String>,
    events: Vec<RawOccurrence>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    has_more: bool,
    #[serde(default, deserialize_with = "lenient_millis")]
    next_poll_ms: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOccurrenceNotification {
    event_id: String,
    name: String,
    timestamp: String,
    data: Value,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCursorNotification {
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawActiveNotification {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    truncated: bool,
    #[serde(default, deserialize_with = "lenient_millis")]
    heartbeat_ms: Option<f64>,
}

/// `notifications/events/error` 与 `notifications/events/terminated` 的公共形状。
#[derive(Debug, Deserialize)]
struct RawErrorNotification {
    error: RawErrorBody,
}

#[derive(Debug, Deserialize)]
struct RawErrorBody {
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    message: Option<String>,
}

// ─── 解析 ─────────────────────────────────────────────────────────────────────

/// 结果必须声明 `resultType: "complete"`（**显式**其它值拒绝）。
///
/// 缺失 `resultType` 按 complete 处理：规范要求携带，但宽容解析避免把
/// 「少写一个标记」的 server 直接判死（结构校验仍会拦住真正的形状错误）。
fn ensure_complete(result_type: Option<&str>) -> Result<(), EventsWireError> {
    match result_type {
        None | Some("complete") => Ok(()),
        Some(_) => Err(EventsWireError::new(REASON_INCOMPLETE_RESULT)),
    }
}

/// 毫秒建议值（`nextPollMs` / `heartbeatMs`）→ u64；非有限或负数忽略。
fn millis(value: Option<f64>) -> Option<u64> {
    value
        .filter(|millis| millis.is_finite() && *millis > 0.0)
        .map(|millis| {
            if millis >= u64::MAX as f64 {
                u64::MAX
            } else {
                millis.round() as u64
            }
        })
}

fn malformed() -> EventsWireError {
    EventsWireError::new(REASON_MALFORMED)
}

/// 建议值字段的宽容反序列化：只接受 JSON number，其它类型 / 显式 `null` 按缺失处理。
///
/// `nextPollMs` / `heartbeatMs` 是**建议**而非契约字段：一个写错类型的建议值
/// 不该让整页结果作废（否则会丢掉同一响应里的事件）。
fn lenient_millis<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<f64>, D::Error> {
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    })
}

pub(crate) fn parse_list_page(value: &Value) -> Result<EventsListPage, EventsWireError> {
    let raw: RawEventsList = serde_json::from_value(value.clone()).map_err(|_| malformed())?;
    ensure_complete(raw.result_type.as_deref())?;
    let mut events = Vec::with_capacity(raw.events.len());
    for descriptor in raw.events {
        if descriptor.name.is_empty() {
            return Err(EventsWireError::new(REASON_EMPTY_NAME));
        }
        let delivery = descriptor
            .delivery
            .iter()
            .filter_map(|mode| DeliveryMode::parse(mode))
            .collect();
        events.push(EventDescriptor {
            name: descriptor.name,
            description: descriptor.description,
            delivery,
            input_schema: descriptor.input_schema,
            payload_schema: descriptor.payload_schema,
        });
    }
    Ok(EventsListPage {
        events,
        next_cursor: raw.next_cursor,
    })
}

fn occurrence(raw: RawOccurrenceNotification) -> Result<Occurrence, EventsWireError> {
    if raw.event_id.is_empty() {
        return Err(EventsWireError::new(REASON_EMPTY_EVENT_ID));
    }
    Ok(Occurrence {
        event_id: raw.event_id,
        name: raw.name,
        timestamp: raw.timestamp,
        data: raw.data,
        cursor: raw.cursor,
    })
}

pub(crate) fn parse_poll_result(value: &Value) -> Result<PollPage, EventsWireError> {
    let raw: RawPollResult = serde_json::from_value(value.clone()).map_err(|_| malformed())?;
    ensure_complete(raw.result_type.as_deref())?;
    let mut events = Vec::with_capacity(raw.events.len());
    for entry in raw.events {
        let raw = RawOccurrenceNotification {
            event_id: entry.event_id,
            name: entry.name,
            timestamp: entry.timestamp,
            data: entry.data,
            cursor: entry.cursor,
        };
        events.push(occurrence(raw)?);
    }
    Ok(PollPage {
        events,
        cursor: raw.cursor,
        truncated: raw.truncated,
        has_more: raw.has_more,
        next_poll_ms: millis(raw.next_poll_ms),
    })
}

/// 通知是否属于 events 面（`notifications/events/*`）。
pub(crate) fn is_events_notification(method: &str) -> bool {
    method.starts_with(EVENTS_NOTIFICATION_PREFIX)
}

/// 通知 → `StreamFrame`；非 events 方法返回 `None`。
pub(crate) fn parse_stream_frame(method: &str, params: Option<&Value>) -> Option<StreamFrame> {
    let frame = match method {
        NOTIFICATION_EVENTS_ACTIVE => {
            let raw: RawActiveNotification = parse_params(params)?;
            StreamFrame::Active {
                cursor: raw.cursor,
                truncated: raw.truncated,
                heartbeat_ms: millis(raw.heartbeat_ms),
            }
        }
        NOTIFICATION_EVENTS_EVENT => {
            match parse_params::<RawOccurrenceNotification>(params).map(occurrence) {
                Some(Ok(entry)) => StreamFrame::Event(entry),
                _ => malformed_frame(method),
            }
        }
        NOTIFICATION_EVENTS_HEARTBEAT => {
            let raw: RawCursorNotification = parse_params(params)?;
            StreamFrame::Heartbeat { cursor: raw.cursor }
        }
        NOTIFICATION_EVENTS_ERROR => match parse_params::<RawErrorNotification>(params) {
            Some(raw) => StreamFrame::Error {
                code: raw.error.code,
                message: raw.error.message.unwrap_or_default(),
            },
            None => malformed_frame(method),
        },
        NOTIFICATION_EVENTS_TERMINATED => match parse_params::<RawErrorNotification>(params) {
            Some(raw) => StreamFrame::Terminated {
                code: raw.error.code,
                message: raw.error.message.unwrap_or_default(),
            },
            None => malformed_frame(method),
        },
        NOTIFICATION_EVENTS_LIST_CHANGED => StreamFrame::ListChanged,
        _ => return None,
    };
    Some(frame)
}

fn malformed_frame(method: &str) -> StreamFrame {
    StreamFrame::Malformed {
        method: method.to_string(),
        reason: REASON_MALFORMED,
    }
}

/// 通知 params → 强类型；缺省按空 object 处理。
///
/// `heartbeat` / `active` 的字段全部可选，规范允许省略整个 `params`；`event` /
/// `error` / `terminated` 的必填字段缺失时仍会解析失败（调用方转 `Malformed`）。
fn parse_params<T: serde::de::DeserializeOwned>(params: Option<&Value>) -> Option<T> {
    let params = params
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    serde_json::from_value(params).ok()
}

/// JSON-RPC 错误分类：是否值得退避重试。
///
/// 规范把「配置 / 权限 / 类型」类错误定义为终态（重试无意义），
/// 只有 `ResourceExhausted` 与传输层错误值得退避。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureClass {
    /// 停订阅（配置错误 / 权限 / 类型移除 / 选项不支持）。
    Terminal(&'static str),
    /// 退避后重试（配额、内部错误、传输）。
    Retry,
}

pub(crate) const REASON_INVALID_PARAMS: &str = "invalid_params";
pub(crate) const REASON_NOT_FOUND: &str = "event_not_found";
pub(crate) const REASON_FORBIDDEN: &str = "event_forbidden";
pub(crate) const REASON_UNSUPPORTED: &str = "event_unsupported";

pub(crate) fn classify_error_code(code: i32) -> FailureClass {
    match code {
        ERROR_INVALID_PARAMS => FailureClass::Terminal(REASON_INVALID_PARAMS),
        ERROR_NOT_FOUND => FailureClass::Terminal(REASON_NOT_FOUND),
        ERROR_FORBIDDEN => FailureClass::Terminal(REASON_FORBIDDEN),
        ERROR_UNSUPPORTED | ERROR_CALLBACK_ENDPOINT => FailureClass::Terminal(REASON_UNSUPPORTED),
        ERROR_RESOURCE_EXHAUSTED => FailureClass::Retry,
        _ => FailureClass::Retry,
    }
}

/// 请求失败分类：JSON-RPC 错误码按 [`classify_error_code`]，其余（传输 / 超时）重试。
pub(crate) fn classify_service_error(error: &ServiceError) -> FailureClass {
    match error {
        ServiceError::McpError(data) => classify_error_code(data.code.0),
        _ => FailureClass::Retry,
    }
}
