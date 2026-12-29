//! CLI 输出脱敏：复用 `peri_config::mcp_redact`，不维护第二份规则。

pub use peri_config::mcp_redact::{redact_json_value, redact_server_config};
