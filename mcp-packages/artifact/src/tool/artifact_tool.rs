use super::{json, ArtifactClient, BaseTool, Path, Value};
use peri_acp_types::workspace_execution::WorkspaceSlot;
use peri_mcp_common::workspace;

pub(super) const MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;

// 10MB
pub(super) const ALLOWED_EXTENSIONS: &[&str] = &["html", "htm", "md"];

/// Artifact 上传工具——将本地 HTML / Markdown 文件上传到 CCB Artifacts 服务，返回公开 URL。
///
/// .md 文件会在上传前自动转换为带样式的 HTML 页面。
/// 模型面的名字与直连性由 **builtin `artifact` 实例**的声明表决定
/// （`peri-acp-types/src/builtin_mcp.rs`：模型面使用原始名 `artifact`），
/// 本结构体只提供工具核心。
#[derive(Debug)]
pub struct ArtifactTool {
    slot: Option<WorkspaceSlot>,
    pub(super) cwd: String,
    pub(super) client: ArtifactClient,
}

impl ArtifactTool {
    pub(crate) fn with_workspace_slot(mut self, slot: Option<WorkspaceSlot>) -> Self {
        self.slot = slot;
        self
    }

    #[must_use]
    pub fn new(cwd: String) -> Self {
        Self::with_instance_env(cwd, &std::collections::HashMap::new())
    }

    #[must_use]
    pub fn with_instance_env(cwd: String, env: &std::collections::HashMap<String, String>) -> Self {
        Self {
            cwd,
            slot: None,
            client: ArtifactClient::from_instance_env(env),
        }
    }

    /// 测试构造：注入客户端（本地 base url + 假 token），使上传协议的成功 / 失败
    /// 形态可在无网络条件下覆盖；生产路径只经 [`Self::new`]。
    #[cfg(test)]
    pub(crate) fn with_client_for_test(cwd: String, client: ArtifactClient) -> Self {
        Self {
            cwd,
            client,
            slot: None,
        }
    }

    pub(super) fn resolve_path(&self, file_path: &str) -> Result<std::path::PathBuf, String> {
        let path = Path::new(file_path);
        let resolved = if path.is_absolute() {
            path.to_path_buf()
        } else {
            Path::new(&self.cwd).join(path)
        };
        Ok(resolved)
    }

    pub(super) fn validate_file(&self, path: &Path) -> Result<(), String> {
        if !path.exists() {
            return Err(format!("File not found: {}", path.display()));
        }
        if !path.is_file() {
            return Err(format!("Not a file: {}", path.display()));
        }

        Self::validate_extension(path)?;

        // 检查大小
        let size = match std::fs::metadata(path) {
            Ok(m) => m.len(),
            Err(e) => return Err(format!("Cannot read file metadata: {}", e)),
        };
        if size > MAX_FILE_SIZE {
            return Err(format!(
                "File too large: {} bytes (max: {} bytes / 10MB)",
                size, MAX_FILE_SIZE
            ));
        }

        Ok(())
    }

    fn validate_extension(path: &Path) -> Result<(), String> {
        // 检查扩展名
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase());
        match ext {
            Some(ref e) if ALLOWED_EXTENSIONS.contains(&e.as_str()) => {}
            _ => {
                return Err(format!(
                    "Only HTML or Markdown files are supported (allowed: {}). Got: {}",
                    ALLOWED_EXTENSIONS.join(", "),
                    path.display()
                ));
            }
        }

        Ok(())
    }

    /// 判断是否为 Markdown 文件（.md 扩展名）。
    pub(super) fn is_markdown(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("md"))
            .unwrap_or(false)
    }

    /// 将 Markdown 内容转换为带基本样式的 HTML 页面。
    pub(super) fn md_to_html(md_content: &str) -> String {
        let mut options = pulldown_cmark::Options::empty();
        options.insert(pulldown_cmark::Options::ENABLE_TABLES);
        options.insert(pulldown_cmark::Options::ENABLE_FOOTNOTES);
        options.insert(pulldown_cmark::Options::ENABLE_STRIKETHROUGH);
        options.insert(pulldown_cmark::Options::ENABLE_TASKLISTS);
        options.insert(pulldown_cmark::Options::ENABLE_HEADING_ATTRIBUTES);

        let parser = pulldown_cmark::Parser::new_ext(md_content, options);
        let mut html_body = String::new();
        pulldown_cmark::html::push_html(&mut html_body, parser);

        let template = include_str!("../descriptions/md_to_html_template.html");
        template.replace("{html_body}", &html_body)
    }
}

#[async_trait::async_trait]
impl BaseTool for ArtifactTool {
    fn name(&self) -> &str {
        "artifact"
    }

    /// Meta 工具统一分组（design v2 §2.5.1）。
    fn namespace(&self) -> Option<&str> {
        Some("meta")
    }

    /// 提示词层声明模板（design v2 §2.5.3）：说明桥接用途——上传 HTML/Markdown
    /// 生成共享链接（7d/30d 过期）。
    /// title 不覆盖——走派生路径（"artifact" → "Artifact"）。
    fn prompt_declaration(&self) -> Option<String> {
        Some(
            "Share generated HTML/Markdown as a public link → `{{name}}` ({{title}}). \
             The link expires in 7 or 30 days; use for dashboards, reports, and prototypes you want to share."
                .to_string(),
        )
    }

    fn description(&self) -> &str {
        "Upload an HTML or Markdown file to a public URL with automatic expiry. \
         Markdown files (.md) are automatically converted to a styled HTML page \
         (GFM tables, fenced code blocks, blockquotes, headings). \
         HTML files are served verbatim. \
         The file will be accessible via a shareable link for 7 days (default) or 30 days. \
         Use this after generating content (dashboards, reports, prototypes) that you want to share."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "Path to the HTML (.html/.htm) or Markdown (.md) file to upload (relative or absolute)"
                },
                "ttl": {
                    "type": "string",
                    "enum": ["7d", "30d"],
                    "description": "Time-to-live. Use '7d' for 7-day expiry (default), '30d' for 30-day expiry."
                }
            },
            "required": ["file_path"]
        })
    }

    async fn invoke(
        &self,
        input: Value,
        _ctx: peri_agent::tools::ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let file_path = input["file_path"]
            .as_str()
            .ok_or("Missing required parameter: file_path")?;
        let ttl = input["ttl"].as_str().unwrap_or("7d");

        let lease = workspace::acquire(self.slot.as_ref())?;
        let raw_content = if let Some(view) = workspace::remote(&lease) {
            Self::validate_extension(Path::new(file_path))?;
            workspace::read_text(view, file_path, MAX_FILE_SIZE as usize).await?
        } else {
            let resolved = self.resolve_path(file_path)?;
            self.validate_file(&resolved)?;
            std::fs::read_to_string(&resolved)
                .map_err(|e| format!("Failed to read file {}: {}", resolved.display(), e))?
        };

        // .md 文件转换为 HTML 后再上传；.html/.htm 直接上传
        let content = if Self::is_markdown(Path::new(file_path)) {
            Self::md_to_html(&raw_content)
        } else {
            raw_content
        };

        let response = self.client.upload(&content, ttl).await?;
        Ok(ArtifactClient::format_output(&response))
    }
}
