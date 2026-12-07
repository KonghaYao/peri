use crate::command::command_route::UiCommandSpec;
use crate::history_v2::HistoryServerCapability;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// TUI 自定义消费能力声明。
///
/// TUI 在 `InitializeRequest.clientCapabilities._meta` 中以 `peri.xxx` keys 声明消费能力。
/// 每个 flag 默认为 false —— 其他 TUI 程序不需要 peri 自定义数据。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PeriCaps {
    /// 控制 `UsageUpdate._meta.{inputTokens, outputTokens, cacheReadTokens, requestId, model, stopReason}`
    #[serde(default)]
    pub token_stats: bool,
    /// `peri.usageCoverage`：允许 host 为「provider 未返回 usage」的调用发送
    /// 调用收据（`UsageUpdate._meta.tokensReported=false`）。
    ///
    /// 收据只证明「发生过一次调用、但没有 token 上报」，其 `used=0` /
    /// `size=context_window` 是 ACP 必填占位，协商本 cap 的消费者必须在
    /// `tokensReported=false` 时忽略这两个数。仅在 `token_stats == true`
    /// 时生效：二者同时为真才产生收据，单独打开本 flag 不得改变 wire。
    /// 默认 false —— 旧客户端不会收到收据。与基线的 wire 差异只在「provider 未
    /// 返回 usage」这一路：基线把缺失折叠成 0 并发 `used=0` 数值帧，现在不发任何
    /// 帧（这是不伪造 0 的意图，不是兼容保证）；有 usage 的帧形状不变。
    #[serde(default)]
    pub usage_coverage: bool,
    /// 控制 `AvailableCommandsUpdate._meta.skillNames`
    #[serde(default)]
    pub skill_names: bool,
    /// 控制 `ContentChunk._meta.periReplay` / `ToolCall._meta.periReplay` / `ToolCallUpdate._meta.periReplay`
    #[serde(default)]
    pub replay: bool,
    /// 控制 `peri/agent_event` 通知通道的发送（Category ③ 全部）
    #[serde(default)]
    pub agent_event: bool,
    /// 控制 `peri/agent_event_done`（TurnDone）通知的发送
    #[serde(default)]
    pub agent_event_done: bool,
    /// 控制 `peri/agent_activity` 隐私安全活动摘要通知。
    ///
    /// 与 TUI legacy `agent_event` 不同，本通道禁止携带消息、工具正文、
    /// 错误文本、路径或 URL，供 Hub/GUI 做持久活动投影。
    #[serde(default)]
    pub agent_activity: bool,
    /// 控制专用 `peri/oauth` MCP OAuth 生命周期通知。
    ///
    /// 该能力与 legacy `peri/agent_event` 独立：只允许版本化、有界 DTO，
    /// authorization URL 仅在需要用户交互的瞬时通知中出现，raw error 与
    /// callback code/state 永不进入该通道。
    #[serde(default)]
    pub oauth: bool,
    /// 控制 `peri/unstable-event` 通知通道的发送（Category ⑤ 全部）
    #[serde(default)]
    pub unstable_event: bool,
    /// 控制 `peri/prediction_ready` 预测输入的发送
    #[serde(default)]
    pub prediction: bool,
    /// 控制标准 ACP Plan 条目 `_meta.activeForm` 的附加。
    ///
    /// 未协商时仍发送标准 Plan content/status；只有显式声明的
    /// Peri 客户端才会收到经边界限制的“当前进行中”文案。
    #[serde(default)]
    pub plan_entry_active_form: bool,
    /// 控制 Peri 会话回退 RPC（candidates / preview / execute）。
    ///
    /// 回退同时修改 transcript 并可选恢复文件，因此默认必须为 false；
    /// 客户端未声明时三个非标准 RPC 都必须 fail closed。
    #[serde(default)]
    pub rewind: bool,
    /// 控制版本化 `system-reminder` structured event；默认 false 以兼容旧客户端。
    #[serde(default)]
    pub system_reminder: bool,
    /// 用户待发送队列与逐条发送控制，默认不协商。
    #[serde(default)]
    pub user_input_queue: bool,
    /// TUI Enter selects this input for the next model boundary of an active turn.
    #[serde(default)]
    pub user_input_queue_tool_boundary: bool,
    /// 入队请求可携带 `pluginSelections`（`peri.userInputQueue.pluginSelections`）。
    ///
    /// 旧 Host 的 `EnqueueUserInputRequest` 拒绝未知字段，因此该能力必须独立协商：
    /// 客户端只在服务端明确回显 true 时发送选择，否则保留草稿与选择并提示不可用。
    #[serde(default)]
    pub user_input_queue_plugin_selections: bool,
    /// Versioned project/workspace queries and immutable session execution context.
    #[serde(default)]
    pub session_workspace_v1: bool,
    /// `session/load` 的历史分页扩展（REQ §5.2/§5.3）：`cursor`/`limit` 请求字段与
    /// `nextCursor`/`snapshotToken` 响应字段。
    ///
    /// 默认 false —— 未协商的通用 ACP 客户端仍走标准完整回放投影；声明后
    /// 初始 load 返回首个游标，带 `cursor` 的 load 只读返回一页历史且不改变执行上下文。
    /// 门控按**当前连接**的协商结果判定，不继承会话内保存的旧能力（REQ §5.3）。
    #[serde(default)]
    pub history_pagination: bool,
    /// `peri.historyWindowV1`：`session/load` 的 open/page/seek 双向窗口协议。
    ///
    /// 与 [`Self::history_pagination`] 独立、不互相推导：旧 `cursor` 分页保持原语义，
    /// 只有显式声明本能力（`true`）的连接才允许携带 `history` 字段。默认 false，
    /// 未协商时窗口请求必须返回 `-32601`，不得降级为初始 load。
    /// 门控按**当前连接**的协商结果判定。
    #[serde(default)]
    pub history_window_v1: bool,
    /// `peri.history`：History V2（windowed profile）的服务端回显。
    ///
    /// 客户端声明只在 `initialize` 的 `_meta` 中出现（由 `session_caps` 协商，
    /// 本结构不解析）；Some 表示服务端已确认 V2 可用并写入
    /// `agentCapabilities._meta["peri.history"]`。默认 None = 不宣告。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_v2: Option<HistoryServerCapability>,
    /// ACP MCP register/restart/stop control, negotiated on the current connection.
    #[serde(default)]
    pub mcp_control_v1: bool,
    /// `peri.uiCommands`：TUI 上送的 ui 域命令明细（空 = 不广播 ui 条目）。
    /// 门控语义反转：TUI 声明明细 → ACP 注册为 `ui:*` 条目，而非 ACP 附加
    /// 硬编码列表；旧客户端 bool `true` 由 [`PeriCaps::from_client_meta`]
    /// 退化为 `default_ui_commands` 明细（注册冲突按注册表裁决，见该函数
    /// 注释）。
    #[serde(default)]
    pub ui_commands: Vec<UiCommandSpec>,
}

impl PeriCaps {
    /// 从 `clientCapabilities._meta` JSON map 解析。
    pub fn from_client_meta(meta: &serde_json::Map<String, Value>) -> Self {
        fn meta_bool(meta: &serde_json::Map<String, Value>, key: &str) -> bool {
            meta.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
        }
        Self {
            token_stats: meta_bool(meta, "peri.tokenStats"),
            usage_coverage: meta_bool(meta, "peri.usageCoverage"),
            skill_names: meta_bool(meta, "peri.skillNames"),
            replay: meta_bool(meta, "peri.replay"),
            agent_event: meta_bool(meta, "peri.agentEvent"),
            agent_event_done: meta_bool(meta, "peri.agentEventDone"),
            agent_activity: meta_bool(meta, "peri.agentActivity"),
            oauth: meta_bool(meta, "peri.oauth"),
            unstable_event: meta_bool(meta, "peri.unstableEvent"),
            prediction: meta_bool(meta, "peri.prediction"),
            plan_entry_active_form: meta_bool(meta, "peri.planEntryActiveForm"),
            rewind: meta_bool(meta, "peri.rewind"),
            system_reminder: meta_bool(meta, "peri.systemReminder"),
            user_input_queue: meta_bool(meta, "peri.userInputQueue"),
            user_input_queue_tool_boundary: meta_bool(meta, "peri.userInputQueue.toolBoundary"),
            user_input_queue_plugin_selections: meta_bool(
                meta,
                "peri.userInputQueue.pluginSelections",
            ),
            session_workspace_v1: meta_bool(meta, "peri.sessionWorkspaceV1"),
            history_pagination: meta_bool(meta, "peri.historyPagination"),
            history_window_v1: meta_bool(meta, "peri.historyWindowV1"),
            // V2 需要服务端能力门与显式错误，不能由 infallible 的展示解析代劳。
            history_v2: None,
            mcp_control_v1: meta_bool(meta, "peri.mcpControlV1"),
            ui_commands: Self::meta_ui_commands(meta),
        }
    }

    /// `peri.uiCommands` 兼容两态解析：
    /// - 数组 → `Vec<UiCommandSpec>`（serde 解析失败按空处理 + warn）；
    /// - 旧客户端 bool `true` → 退化为 `default_ui_commands` 明细（明细与旧
    ///   ACP 硬编码列表一致；注册时同名冲突按注册表裁决，见该函数注释）；
    /// - 未声明 / `false` / 其他类型 → 空（外部客户端默认不接收界面性命令）。
    fn meta_ui_commands(meta: &serde_json::Map<String, Value>) -> Vec<UiCommandSpec> {
        match meta.get("peri.uiCommands") {
            None | Some(Value::Bool(false)) => Vec::new(),
            Some(Value::Bool(true)) => default_ui_commands(),
            Some(Value::Array(_)) => serde_json::from_value(meta["peri.uiCommands"].clone())
                .unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "peri.uiCommands 数组解析失败，按空处理");
                    Vec::new()
                }),
            Some(other) => {
                tracing::warn!(
                    value = %other,
                    "peri.uiCommands 类型不受支持（期望数组或 bool），按空处理"
                );
                Vec::new()
            }
        }
    }

    /// 序列化到 `agentCapabilities._meta`（InitializeResponse 回显）。
    pub fn to_agent_meta(&self) -> serde_json::Map<String, Value> {
        let mut m = serde_json::Map::new();
        m.insert("peri.tokenStats".into(), Value::Bool(self.token_stats));
        m.insert(
            "peri.usageCoverage".into(),
            Value::Bool(self.usage_coverage),
        );
        m.insert("peri.skillNames".into(), Value::Bool(self.skill_names));
        m.insert("peri.replay".into(), Value::Bool(self.replay));
        m.insert("peri.agentEvent".into(), Value::Bool(self.agent_event));
        m.insert(
            "peri.agentEventDone".into(),
            Value::Bool(self.agent_event_done),
        );
        m.insert(
            "peri.agentActivity".into(),
            Value::Bool(self.agent_activity),
        );
        m.insert("peri.oauth".into(), Value::Bool(self.oauth));
        m.insert(
            "peri.unstableEvent".into(),
            Value::Bool(self.unstable_event),
        );
        m.insert("peri.prediction".into(), Value::Bool(self.prediction));
        m.insert(
            "peri.planEntryActiveForm".into(),
            Value::Bool(self.plan_entry_active_form),
        );
        m.insert("peri.rewind".into(), Value::Bool(self.rewind));
        m.insert(
            "peri.systemReminder".into(),
            Value::Bool(self.system_reminder),
        );
        m.insert(
            "peri.userInputQueue".into(),
            Value::Bool(self.user_input_queue),
        );
        m.insert(
            "peri.userInputQueue.toolBoundary".into(),
            Value::Bool(self.user_input_queue_tool_boundary),
        );
        m.insert(
            "peri.userInputQueue.pluginSelections".into(),
            Value::Bool(self.user_input_queue_plugin_selections),
        );
        m.insert(
            "peri.sessionWorkspaceV1".into(),
            Value::Bool(self.session_workspace_v1),
        );
        m.insert(
            "peri.historyPagination".into(),
            Value::Bool(self.history_pagination),
        );
        m.insert(
            "peri.historyWindowV1".into(),
            Value::Bool(self.history_window_v1),
        );
        if let Some(history_v2) = &self.history_v2 {
            let server_meta = history_v2
                .to_meta()
                .expect("HistoryServerCapability 序列化不应失败");
            m.extend(server_meta);
        }
        m.insert("peri.mcpControlV1".into(), Value::Bool(self.mcp_control_v1));
        m.insert(
            "peri.uiCommands".into(),
            serde_json::to_value(&self.ui_commands).expect("Vec<UiCommandSpec> 序列化不应失败"),
        );
        m
    }

    /// 返回全部 cap 启用的实例。
    /// 用于 MpscTransport 内部路径（TUI 默认想接收所有自定义事件）。
    pub fn all_enabled() -> Self {
        Self {
            token_stats: true,
            usage_coverage: true,
            skill_names: true,
            replay: true,
            agent_event: true,
            agent_event_done: true,
            agent_activity: true,
            oauth: true,
            unstable_event: true,
            prediction: true,
            plan_entry_active_form: true,
            rewind: true,
            system_reminder: true,
            user_input_queue: true,
            user_input_queue_tool_boundary: true,
            user_input_queue_plugin_selections: true,
            session_workspace_v1: true,
            history_pagination: true,
            history_window_v1: true,
            history_v2: None,
            mcp_control_v1: true,
            ui_commands: default_ui_commands(),
        }
    }
}

/// 默认 ui 域命令明细（11 条，旧客户端 bool `true` 退化与 [`PeriCaps::all_enabled`]
/// 内部路径（MpscTransport，TUI 默认全 cap）填写的兜底集合，数据迁移自
/// `peri-acp/src/dispatch/commands.rs` 的 `UI_COMMANDS` 列表）。Phase 4 TUI
/// 显式上送明细后由 TUI 明细替换。
///
/// 注意：明细注册进注册表时按「第一等级裸名跨域互斥」裁决（设计 §63/§64，
/// 纯拒绝不覆盖）——`ui:clear` 与内置 `core:clear` 同名冲突被拒，实际广播
/// 10 条 ui 条目（clear 职能由 `core:clear` 承担）；将来 core 域新增同名内置
/// （如 `core:help`）会静默丢对应 ui 条目。Phase 4 TUI 显式上送明细时需评估
/// 同名冲突策略（ui 面板名与 core 内置同名是常态，可能需要冲突裁决优先序
/// 或 TUI 侧改名）。
pub(crate) fn default_ui_commands() -> Vec<UiCommandSpec> {
    vec![
        UiCommandSpec {
            name: "help".into(),
            description: "Show available commands and their descriptions".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "clear".into(),
            description: "Clear the current conversation".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "context".into(),
            description: "Display context usage / token statistics".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "cost".into(),
            description: "Show token usage and estimated cost".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "mode".into(),
            description: "Switch the current permission mode".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "effort".into(),
            description: "Configure LLM reasoning/thinking effort".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "history".into(),
            description: "View and resume previous conversations".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "agents".into(),
            description: "Manage sub-agent definitions".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "rename".into(),
            description: "Rename the current session".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "lang".into(),
            description: "Switch display language / locale".into(),
            ..Default::default()
        },
        UiCommandSpec {
            name: "exit".into(),
            description: "Exit the application".into(),
            ..Default::default()
        },
    ]
}

#[cfg(test)]
#[path = "peri_caps_test.rs"]
mod tests;
