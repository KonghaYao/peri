//! 跨实现分页游标：base64url(JSON `{v:1,o,a}`)，与 Bun `swarm/files.ts` 互认。
//!
//! 编码不补 padding、只用 URL-safe 字母表；解码按 `Buffer.from(value,'base64url')`
//! 的宽松语义丢弃不完整的尾部位。JSON 字段顺序必须是 `v,o,a`，否则同一分页位置
//! 会产出不同字符串，跨实现对照就失去意义。

use serde::Serialize;
use serde_json::Value;

use crate::errors::{ErrorCode, SwarmError};

use super::path;

const INVALID_CURSOR: &str = "page must be a cursor returned by a previous list.";
const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// 排序方向；游标与之绑定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileOrder {
    /// `/workspace` 字典序。
    Asc,
    /// 反向字典序（默认）。
    Desc,
}

impl FileOrder {
    /// `order` query 参数：缺省 `desc`，只接受 `asc|desc`。
    pub(crate) fn parse(value: Option<&str>) -> Result<Self, SwarmError> {
        match value {
            None | Some("desc") => Ok(Self::Desc),
            Some("asc") => Ok(Self::Asc),
            Some(_) => Err(SwarmError::new(
                ErrorCode::InvalidRequest,
                "order must be asc or desc.",
            )),
        }
    }

    /// 游标里的 `o` 字段。
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

/// 解码后的 keyset 位置；`order` 已由调用方绑定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cursor {
    /// 上一页最后一条的逻辑路径。
    pub(crate) path: String,
}

fn invalid_cursor() -> SwarmError {
    SwarmError::new(ErrorCode::InvalidRequest, INVALID_CURSOR)
}

/// 编码一个分页游标；同一个 `(order, path)` 在 Bun 与 Rust 产出相同字节。
#[must_use]
pub(crate) fn encode_cursor(order: FileOrder, path: &str) -> String {
    #[derive(Serialize)]
    struct Wire<'a> {
        v: u8,
        o: &'a str,
        a: &'a str,
    }
    let text = serde_json::to_string(&Wire {
        v: 1,
        o: order.as_str(),
        a: path,
    })
    .expect("cursor wire format is always serializable");
    base64url_encode(text.as_bytes())
}

/// 解码并校验游标；`order` 不匹配与格式错误都是 400 `invalid_request`。
pub(crate) fn decode_cursor(value: &str, order: FileOrder) -> Result<Cursor, SwarmError> {
    if value.is_empty() || !value.bytes().all(is_base64url_byte) {
        return Err(invalid_cursor());
    }
    let bytes = base64url_decode(value).ok_or_else(invalid_cursor)?;
    let text = String::from_utf8(bytes).map_err(|_| invalid_cursor())?;
    let parsed: Value = serde_json::from_str(&text).map_err(|_| invalid_cursor())?;
    let Some(object) = parsed.as_object() else {
        return Err(invalid_cursor());
    };
    // JS 的 `record.v !== 1` 接受 1 与 1.0，拒绝 "1"/true。
    if object.get("v").and_then(Value::as_f64) != Some(1.0) {
        return Err(invalid_cursor());
    }
    if object.get("o").and_then(Value::as_str) != Some(order.as_str()) {
        return Err(invalid_cursor());
    }
    let Some(path) = object.get("a").and_then(Value::as_str) else {
        return Err(invalid_cursor());
    };
    path::validate_listing_key(path).map_err(|_| invalid_cursor())?;
    Ok(Cursor {
        path: path.to_owned(),
    })
}

fn is_base64url_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(*chunk.get(1).unwrap_or(&0));
        let third = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (first << 16) | (second << 8) | third;
        out.push(char::from(
            BASE64URL_ALPHABET[(triple >> 18) as usize & 0x3f],
        ));
        out.push(char::from(
            BASE64URL_ALPHABET[(triple >> 12) as usize & 0x3f],
        ));
        if chunk.len() > 1 {
            out.push(char::from(
                BASE64URL_ALPHABET[(triple >> 6) as usize & 0x3f],
            ));
        }
        if chunk.len() > 2 {
            out.push(char::from(BASE64URL_ALPHABET[triple as usize & 0x3f]));
        }
    }
    out
}

fn base64url_value(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

/// 宽松解码：缺省 padding 与不完整尾部位都按 Node/Bun 的行为丢弃。
fn base64url_decode(value: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(value.len() / 4 * 3 + 2);
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for byte in value.bytes() {
        accumulator = (accumulator << 6) | base64url_value(byte)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
#[path = "cursor_test.rs"]
mod tests;
