//! 会话声明的 per-server 工具白名单（OpenAI `mcp.allowed_tools`）。
//!
//! 本模块是 `allowed_tools` **唯一**的解析权威：入站 HTTP 校验（`peri-swarm`）、
//! ACP `_meta` 消费（`peri-acp`）与桥接准入（`peri-middlewares`）都调用
//! [`ToolAllowlist::parse`]，不得各自解释形状。
//!
//! 语义是**收窄**：声明只决定「该 server 的哪些工具可被准入」，不产生授权、
//! 不涉及审批，也不能把被部署关闭的能力重新打开。身份匹配严格按
//! `(server_label, 原始 wire 工具名)` 的**字节相等**（区分大小写）：
//! effective 名经过有损净化，禁止反拆或大小写折叠。
//!
//! 已核实的事实（rmcp 3.12.0 `model/tool.rs` 文档）：工具注解（`readOnlyHint`）
//! 明确不可作为客户端的使用决策依据。因此 `{"read_only": true}` 不受理
//! （[`TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE`]），也不存在“server 自称只读
//! 就放行”的路径。

use std::collections::BTreeSet;

use serde_json::{Map, Value};

/// 单个工具名的字节上限（防御性边界；不引入新依赖）。
pub const MAX_TOOL_NAME_BYTES: usize = 128;

/// 一条声明可列出的工具名上限（含重复，计数在去重前）。
pub const MAX_ALLOWED_TOOL_NAMES: usize = 256;

/// `{"read_only": true}` 的拒绝原因：无法作为授权依据。
pub const TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE: &str = "read_only_unavailable";

/// 会话声明的 per-server 工具白名单。
///
/// `tool_names == None` 表示“声明存在但不收窄”（`{}` / `{"read_only": false}` /
/// `{"tool_names": null}`）；这种声明在 [`ToolAllowlist::parse`] 里归一为 `Ok(None)`，
/// 不会在配置里留下一个无事可做的策略。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAllowlist {
    tool_names: Option<BTreeSet<String>>,
}

/// 严格解析失败：`path` 是**相对后缀**（`[0]` / `tool_names` / `read_only`），
/// 由调用方拼接字段前缀（例如 `tools[0].allowed_tools.tool_names[2]`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolAllowlistError {
    /// 相对后缀；空串表示错误就在 `allowed_tools` 本身。
    pub path: String,
    /// 稳定的原因码（静态字符串，可直接进日志与错误详情）。
    pub reason: &'static str,
}

impl ToolAllowlistError {
    fn new(path: impl Into<String>, reason: &'static str) -> Self {
        Self {
            path: path.into(),
            reason,
        }
    }
}

impl ToolAllowlist {
    /// 严格解析一条 `allowed_tools` 声明。
    ///
    /// - `Null` / 缺省由调用方处理，这里同样视为「无策略」；
    /// - 字符串数组：原始工具名集合（空数组 = 该 server 全部工具不可达）；
    /// - 对象：只接受 `tool_names` 与 `read_only: false`，其余一律拒绝；
    /// - `{}` / `{"read_only": false}` / `{"tool_names": null}` ⇒ `Ok(None)`（不收窄）。
    pub fn parse(value: &Value) -> Result<Option<Self>, ToolAllowlistError> {
        match value {
            Value::Null => Ok(None),
            Value::Array(items) => {
                let names = parse_names(items, "")?;
                Ok(Some(Self {
                    tool_names: Some(names),
                }))
            }
            Value::Object(map) => parse_object(map),
            _ => Err(ToolAllowlistError::new("", "not_array_or_object")),
        }
    }

    /// `Some(∅)`：该 server 的工具全部不可达（仍连接、仍发现）。
    pub fn denies_all(&self) -> bool {
        self.tool_names.as_ref().is_some_and(BTreeSet::is_empty)
    }

    /// 原始工具名是否被本策略准入（**字节相等**，区分大小写）。
    pub fn admits(&self, tool_name: &str) -> bool {
        match &self.tool_names {
            None => true,
            Some(names) => names.contains(tool_name),
        }
    }

    /// 声明的原始工具名集合；`None` 表示不收窄。
    pub fn declared_names(&self) -> Option<&BTreeSet<String>> {
        self.tool_names.as_ref()
    }
}

fn parse_object(map: &Map<String, Value>) -> Result<Option<ToolAllowlist>, ToolAllowlistError> {
    // 先判定 `read_only`：它是契约级不支持的授权依据，不受其他键影响，
    // 也不存在“注解只读 ⇒ 放行”的降级路径。
    if let Some(read_only) = map.get("read_only") {
        match read_only {
            Value::Bool(false) => {}
            Value::Bool(true) => {
                return Err(ToolAllowlistError::new(
                    "read_only",
                    TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE,
                ))
            }
            _ => {
                return Err(ToolAllowlistError::new(
                    "read_only",
                    "read_only_not_a_boolean",
                ))
            }
        }
    }
    // `serde_json::Map` 默认按 key 排序：未知键的报错路径因此是确定的。
    for key in map.keys() {
        if key != "read_only" && key != "tool_names" {
            return Err(ToolAllowlistError::new(key.clone(), "unknown_key"));
        }
    }
    match map.get("tool_names") {
        // 官方可选字段缺省：不产生收窄。
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let names = parse_names(items, "tool_names")?;
            Ok(Some(ToolAllowlist {
                tool_names: Some(names),
            }))
        }
        Some(_) => Err(ToolAllowlistError::new(
            "tool_names",
            "tool_names_not_an_array",
        )),
    }
}

fn parse_names(items: &[Value], prefix: &str) -> Result<BTreeSet<String>, ToolAllowlistError> {
    if items.len() > MAX_ALLOWED_TOOL_NAMES {
        return Err(ToolAllowlistError::new(prefix, "too_many_names"));
    }
    let mut names = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let path = if prefix.is_empty() {
            format!("[{index}]")
        } else {
            format!("{prefix}[{index}]")
        };
        let Some(name) = item.as_str() else {
            return Err(ToolAllowlistError::new(path, "tool_name_not_a_string"));
        };
        if name.trim().is_empty() {
            return Err(ToolAllowlistError::new(path, "tool_name_empty"));
        }
        if name.len() > MAX_TOOL_NAME_BYTES {
            return Err(ToolAllowlistError::new(path, "tool_name_too_long"));
        }
        names.insert(name.to_owned());
    }
    Ok(names)
}

#[cfg(test)]
#[path = "mcp_tool_policy_test.rs"]
mod tests;
