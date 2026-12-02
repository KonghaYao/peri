//! 外层 Bearer 校验。
//!
//! 与 Bun `tokenMatches` 一致：只接受 `Authorization: Bearer <token>`（前缀大小写
//! 敏感），长度不等直接失败，长度相等时逐字节常量时间比较，不提前退出。
//! token 只在内存中存在，不写日志、不进错误消息。

use crate::errors::{ErrorCode, SwarmError};

/// 配置好的外层 token。
#[derive(Clone, PartialEq, Eq)]
pub struct ExpectedToken(Vec<u8>);

impl std::fmt::Debug for ExpectedToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ExpectedToken(<redacted>)")
    }
}

impl ExpectedToken {
    /// 校验并保存 token：非空且不含空白字符；消息不回显取值。
    pub fn new(token: &str) -> Result<Self, SwarmError> {
        if token.is_empty() || token.chars().any(char::is_whitespace) {
            return Err(SwarmError::new(
                ErrorCode::InvalidConfig,
                "PERI_SWARM_BUN_TOKEN must be non-empty and contain no whitespace.",
            ));
        }
        Ok(Self(token.as_bytes().to_vec()))
    }

    /// 从环境变量取值解析：未设置 → `None`，非法 → `invalid_config`。
    pub fn from_env_value(value: Option<&str>) -> Result<Option<Self>, SwarmError> {
        value.map(Self::new).transpose()
    }

    /// 校验一个 `Authorization` 头。
    #[must_use]
    pub fn matches(&self, header: Option<&str>) -> bool {
        let Some(header) = header else {
            return false;
        };
        let Some(actual) = header.strip_prefix("Bearer ") else {
            return false;
        };
        constant_time_eq(actual.as_bytes(), &self.0)
    }
}

/// 定长常量时间比较：长度不等返回 false，否则时间与首个差异位置无关。
fn constant_time_eq(actual: &[u8], expected: &[u8]) -> bool {
    if actual.len() != expected.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left, right) in actual.iter().zip(expected) {
        difference |= left ^ right;
    }
    difference == 0
}

#[cfg(test)]
#[path = "auth_test.rs"]
mod tests;
