use super::WEB_CREDIBILITY_WARNING;
use super::{
    async_tasks, async_trait, fmt, shell, web_common, BaseTool, Debug, Deserialize, Formatter,
    Value,
};

/// Tavily 兼容抓取后端默认地址（MCP 实例 env 未提供时使用）。
pub(super) const TAVILY_BASE_URL: &str = "https://tavily.claude-code-best.win";

/// MCP 实例 env 键：抓取后端根地址。
pub(super) const ENV_BASE_URL: &str = "PERI_WEB_FETCH_URL";

/// MCP 实例 env 键：可选的 Bearer 凭据（缺省或空串 = 不发送 `Authorization`）。
pub(super) const ENV_TOKEN: &str = "PERI_WEB_FETCH_TOKEN";

/// 内容截断行数上限
pub(super) const MAX_CONTENT_LINES: usize = 2000;

/// 内容字节数上限（兜底：行数未超限但总字节过大时触发）
pub(super) const MAX_CONTENT_CHARS: usize = 100_000;

/// 提取 API 响应体上限（客户端强制；与源网页实际大小无关）。
pub(super) const MAX_RESPONSE_BYTES: u64 = 10 * 1024 * 1024;

/// 非 2xx 错误正文进入工具结果的显示上限。
pub(super) const MAX_ERROR_BODY_DISPLAY_BYTES: usize = 4 * 1024;

/// Tavily /extract 响应结构
#[derive(Deserialize)]
pub(super) struct TavilyExtractResponse {
    pub(super) results: Vec<TavilyExtractItem>,
    #[serde(default)]
    pub(super) failed_results: Vec<TavilyExtractFailure>,
}

#[derive(Deserialize)]
pub(super) struct TavilyExtractItem {
    pub(super) raw_content: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TavilyExtractFailure {
    pub(super) error: Option<String>,
}

/// WebFetch 工具 — 通过 Tavily 兼容 API 抓取 URL 内容
pub struct WebFetchTool {
    slot: Option<peri_acp_types::workspace_execution::WorkspaceSlot>,
    /// Tavily 兼容后端根地址（缺省 [`TAVILY_BASE_URL`]；测试可注入本地桩）。
    pub(super) base_url: String,
    /// Bearer 凭据；`None` = 不发送 `Authorization`（缺省行为）。
    pub(super) token: Option<String>,
}

impl Debug for WebFetchTool {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebFetchTool")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

pub(super) const WEB_FETCH_DESCRIPTION: &str = include_str!("../descriptions/web_fetch.md");

impl WebFetchTool {
    pub(crate) fn with_workspace_slot(
        mut self,
        slot: Option<peri_acp_types::workspace_execution::WorkspaceSlot>,
    ) -> Self {
        self.slot = slot;
        self
    }

    /// 默认实例构造：使用编译期默认后端、无凭据。
    #[must_use]
    pub fn new() -> Self {
        Self::from_instance_env(&std::collections::HashMap::new())
    }

    /// MCP 实例环境构造；只解释传给本 MCP 实例的环境，不读取宿主进程环境。
    ///
    /// 实例环境在连接建立时冻结，连接重建时由调用方再次提供：
    /// `PERI_WEB_FETCH_URL` 缺省为内置公共服务，`PERI_WEB_FETCH_TOKEN`
    /// 缺省（或空串）时不发送凭据。
    #[must_use]
    pub fn from_instance_env(env: &std::collections::HashMap<String, String>) -> Self {
        let base_url = env
            .get(ENV_BASE_URL)
            .cloned()
            .unwrap_or_else(|| TAVILY_BASE_URL.into());
        let token = env
            .get(ENV_TOKEN)
            .filter(|token| !token.is_empty())
            .cloned();
        Self {
            base_url,
            token,
            slot: None,
        }
    }

    /// 测试构造：注入端点（本地回环桩），使抓取协议的 200 / 非 2xx 形态可在
    /// 无网络条件下覆盖；生产路径只经 [`Self::new`] / [`Self::from_instance_env`]。
    #[cfg(test)]
    pub(crate) fn with_endpoint_for_test(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            token: None,
            slot: None,
        }
    }
}

impl Default for WebFetchTool {
    fn default() -> Self {
        Self::new()
    }
}

/// 按行数 + 字节数两层截断内容
/// 1. 先按行数截断（行数超限时触发落盘）
/// 2. 再按字节数兜底（行数未超限但字节超限时也触发落盘）
pub(super) fn truncate_content(content: &str, max_lines: usize) -> String {
    truncate_with_hint(content, max_lines, || {
        shell::persist_truncated_output(content)
    })
}

fn truncate_with_hint(content: &str, max_lines: usize, hint: impl FnOnce() -> String) -> String {
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() > max_lines {
        // 行数超限：head 截断 + 落盘 + 字节兜底检查
        let truncated: String = lines[..max_lines].join("\n");
        let persist_hint = hint();
        let mut result = format!(
            "{truncated}\n[Content truncated: original had {} lines]{persist_hint}",
            lines.len()
        );
        // 行截断后仍可能字节超限（截断后的头部 + 提示信息）
        if result.len() > MAX_CONTENT_CHARS {
            let byte_truncated = async_tasks::truncate_bytes(&result, MAX_CONTENT_CHARS);
            result = format!(
                "{byte_truncated}\n[Output truncated: exceeds {} byte limit]{persist_hint}",
                MAX_CONTENT_CHARS
            );
        }
        return result;
    }
    // 行数未超限，检查字节数
    if content.len() > MAX_CONTENT_CHARS {
        let persist_hint = hint();
        let byte_truncated = async_tasks::truncate_bytes(content, MAX_CONTENT_CHARS);
        return format!(
            "{byte_truncated}\n[Content truncated: exceeds {} byte limit]{persist_hint}",
            MAX_CONTENT_CHARS
        );
    }
    content.to_string()
}

/// 校验并解析模型传入的 URL：只允许 http/https。
///
/// 该检查只约束客户端发给提取后端的 URL scheme，不涉及重定向、DNS 或
/// 私网访问策略——源网页访问策略由提取服务负责。
pub(super) fn parse_allowed_url(url: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("Invalid URL: {e}"))?;
    match parsed.scheme() {
        "http" | "https" => Ok(parsed),
        scheme => Err(format!(
            "Unsupported URL scheme '{scheme}': only http and https are allowed"
        )),
    }
}

#[async_trait]
impl BaseTool for WebFetchTool {
    fn name(&self) -> &str {
        "WebFetch"
    }

    /// 网络工具分组（design v2 §2.5.1：同类工具按 namespace 组织声明段）。
    fn namespace(&self) -> Option<&str> {
        Some("web")
    }

    /// 提示词层声明模板（design v2 §2.5.3）。
    /// title 不覆盖——走 `BaseTool::tool_description` 默认路径由 name 推导。
    fn prompt_declaration(&self) -> Option<String> {
        Some(
            "Fetch a URL you have reason to trust → `{{name}}` ({{title}}). Retrieve URLs with `{{name}}`, never `curl` via Bash."
                .to_string(),
        )
    }

    fn description(&self) -> &str {
        WEB_FETCH_DESCRIPTION
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The full URL to fetch (http/https)"
                },
                "prompt": {
                    "type": "string",
                    "description": "Optional. Guidance prompt for how to use the fetched content, prepended to the result for the LLM"
                }
            },
            "required": ["url"]
        })
    }

    fn timeout(&self) -> Option<std::time::Duration> {
        None
    }

    async fn invoke(
        &self,
        input: Value,
        _ctx: peri_agent::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let lease = peri_mcp_common::workspace::acquire(self.slot.as_ref())?;
        let url = input["url"].as_str().ok_or("Missing url parameter")?;
        let parsed_url = parse_allowed_url(url)?;
        let prompt = input["prompt"].as_str();

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

        let body = serde_json::json!({
            "urls": [parsed_url.as_str()]
        });

        let mut request = client
            .post(format!("{}/extract", self.base_url.trim_end_matches('/')))
            .json(&body);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }

        let resp = request
            .send()
            .await
            .map_err(|e| format!("Extract request failed: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = web_common::read_body_capped(resp, MAX_RESPONSE_BYTES, "Extract").await?;
            let text = String::from_utf8_lossy(&body);
            let text = async_tasks::truncate_bytes(&text, MAX_ERROR_BODY_DISPLAY_BYTES);
            return Err(format!("Extract API returned HTTP {status}: {text}").into());
        }

        let body = web_common::read_body_capped(resp, MAX_RESPONSE_BYTES, "Extract").await?;
        let tavily: TavilyExtractResponse = serde_json::from_slice(&body)
            .map_err(|e| format!("Failed to parse extract response: {e}"))?;

        // 检查 failed_results
        let errors: Vec<String> = tavily
            .failed_results
            .iter()
            .filter_map(|f| f.error.clone())
            .collect();
        if !errors.is_empty() {
            return Err(format!("Extract failed: {}", errors.join("; ")).into());
        }

        // 从 results 中提取内容
        let raw_content = tavily
            .results
            .first()
            .and_then(|r| r.raw_content.as_deref())
            .unwrap_or("");

        if raw_content.is_empty() {
            return Ok(format!(
                "{WEB_CREDIBILITY_WARNING}No content extracted from the URL."
            ));
        }

        let truncated = if let Some(view) = peri_mcp_common::workspace::remote(&lease) {
            let hint = if raw_content.len() > MAX_CONTENT_CHARS
                || raw_content.lines().nth(MAX_CONTENT_LINES).is_some()
            {
                match peri_mcp_common::workspace::persist(view, raw_content).await {
                    Ok(path) => format!("\nFull output saved to {path}"),
                    Err(error) => format!("\nFull output not saved in this workspace ({error})."),
                }
            } else {
                String::new()
            };
            truncate_with_hint(raw_content, MAX_CONTENT_LINES, || hint)
        } else {
            truncate_content(raw_content, MAX_CONTENT_LINES)
        };

        let result = match prompt {
            Some(p) => format!("{WEB_CREDIBILITY_WARNING}Prompt: {p}\n\n{truncated}"),
            None => format!("{WEB_CREDIBILITY_WARNING}{truncated}"),
        };

        Ok(result)
    }

    fn output_char_limit(&self) -> Option<usize> {
        // WebFetch 已有自己的行级+字节级双重截断（2000 行 / 100KB），
        // 且 truncate_content 内调用了 persist_truncated_output 生成落盘
        // 路径提示。若在此处再设 output_char_limit，tool_dispatch.rs 的
        // 二次截断会把末尾的路径提示吃掉。返回 None 让工具自身的截断+落盘
        // 逻辑完整传递到 LLM。
        None
    }
}
