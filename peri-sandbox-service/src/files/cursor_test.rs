//! 游标 wire format 与 UTF-16 排序的契约测试。
//!
//! 期望字符串由仓库内的 Bun 实现生成（命令见 `cursor_test` 注释），任何字段
//! 顺序、padding 或字母表变化都会让跨实现续页失效。

use std::cmp::Ordering;

use crate::errors::ErrorCode;
use crate::files::list::compare_segments;

use super::*;

/// Bun：`encodeCursor("asc","/workspace/a.txt")`。
const BUN_ASC_ASCII: &str = "eyJ2IjoxLCJvIjoiYXNjIiwiYSI6Ii93b3Jrc3BhY2UvYS50eHQifQ";
/// Bun：`encodeCursor("desc","/workspace/😀.txt")`。
const BUN_DESC_ASTRAL: &str = "eyJ2IjoxLCJvIjoiZGVzYyIsImEiOiIvd29ya3NwYWNlL_CfmIAudHh0In0";

fn encoded(json: &[u8]) -> String {
    base64url_encode(json)
}

#[test]
fn bun_cursors_decode_and_reencode_byte_for_byte() {
    // 生成命令（Bun 1.4.4）：
    //   bun -e 'import {encodeCursor} from "./npm-packages/peri-sandbox/src/swarm/files.ts";
    //           console.log(encodeCursor("asc","/workspace/a.txt"));
    //           console.log(encodeCursor("desc","/workspace/😀.txt"));'
    assert_eq!(
        encode_cursor(FileOrder::Asc, "/workspace/a.txt"),
        BUN_ASC_ASCII
    );
    assert_eq!(
        encode_cursor(FileOrder::Desc, "/workspace/😀.txt"),
        BUN_DESC_ASTRAL
    );
    assert_eq!(
        decode_cursor(BUN_ASC_ASCII, FileOrder::Asc).unwrap(),
        Cursor {
            path: "/workspace/a.txt".to_owned()
        }
    );
    assert_eq!(
        decode_cursor(BUN_DESC_ASTRAL, FileOrder::Desc).unwrap(),
        Cursor {
            path: "/workspace/😀.txt".to_owned()
        }
    );
}

#[test]
fn base64url_matches_standard_vectors() {
    assert_eq!(base64url_encode(b""), "");
    assert_eq!(base64url_encode(b"f"), "Zg");
    assert_eq!(base64url_encode(b"fo"), "Zm8");
    assert_eq!(base64url_encode(b"foo"), "Zm9v");
    assert_eq!(base64url_encode(b"foob"), "Zm9vYg");
    assert_eq!(base64url_encode(b"fooba"), "Zm9vYmE");
    assert_eq!(base64url_encode(b"foobar"), "Zm9vYmFy");
    // 宽松解码：缺 padding 与不完整尾部位按 Node/Bun 丢弃。
    assert_eq!(base64url_decode("Zg").unwrap(), b"f");
    assert_eq!(base64url_decode("Z").unwrap(), b"");
    assert_eq!(base64url_decode("Zm9vYg").unwrap(), b"foob");
    assert!(base64url_decode("Zm9vYg==").is_none());
}

#[test]
fn malformed_cursors_are_invalid_requests() {
    let message = "page must be a cursor returned by a previous list.";
    let cases = [
        String::new(),
        "!!!!".to_owned(),
        "a+b".to_owned(),
        "a/b".to_owned(),
        "a=b".to_owned(),
        encoded(b"not json"),
        encoded(b"null"),
        encoded(b"[]"),
        encoded(b"{\"v\":1,\"o\":\"asc\"}"),
        encoded(b"{\"v\":2,\"o\":\"asc\",\"a\":\"/workspace/a\"}"),
        encoded(b"{\"v\":\"1\",\"o\":\"asc\",\"a\":\"/workspace/a\"}"),
        encoded(b"{\"v\":1,\"o\":\"desc\",\"a\":\"/workspace/a\"}"),
        encoded(b"{\"v\":1,\"o\":\"asc\",\"a\":7}"),
        encoded(b"{\"v\":1,\"o\":\"asc\",\"a\":\"/workspace/../a\"}"),
        encoded(b"{\"v\":1,\"o\":\"asc\",\"a\":\"/workspace\"}"),
        // 非 UTF-8 的 JSON 负载。
        encoded(&[0xff, 0xfe]),
    ];
    for case in cases {
        let error = decode_cursor(&case, FileOrder::Asc).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidRequest, "{case}");
        assert_eq!(error.message(), message, "{case}");
    }
    // 1.0 在 JS 里等于 1，必须接受。
    assert!(decode_cursor(
        &encoded(b"{\"v\":1.0,\"o\":\"asc\",\"a\":\"/workspace/a\"}"),
        FileOrder::Asc
    )
    .is_ok());
    assert!(decode_cursor(
        &encoded(b"{\"v\":1,\"o\":\"desc\",\"a\":\"/workspace/a\"}"),
        FileOrder::Desc
    )
    .is_ok());
}

#[test]
fn order_parses_only_asc_and_desc() {
    assert_eq!(FileOrder::parse(None).unwrap(), FileOrder::Desc);
    assert_eq!(FileOrder::parse(Some("desc")).unwrap(), FileOrder::Desc);
    assert_eq!(FileOrder::parse(Some("asc")).unwrap(), FileOrder::Asc);
    for value in ["ASC", "", "up", "1"] {
        let error = FileOrder::parse(Some(value)).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidRequest);
        assert_eq!(error.message(), "order must be asc or desc.");
    }
    assert_eq!(FileOrder::Asc.as_str(), "asc");
    assert_eq!(FileOrder::Desc.as_str(), "desc");
}

#[test]
fn sorting_is_utf16_code_unit_order() {
    let mut names = vec!["\u{ffff}", "😀", "a", "\u{e000}", "中", "\u{fffd}", "Z"];
    names.sort_by(|left, right| compare_segments(&[(*left).to_owned()], &[(*right).to_owned()]));
    assert_eq!(
        names,
        vec!["Z", "a", "中", "😀", "\u{e000}", "\u{fffd}", "\u{ffff}"]
    );

    // 字节序会把补充平面排到 `E000-FFFF` 之后；UTF-16 序相反，这正是游标
    // 必须用 `encode_utf16().cmp()` 的原因。
    assert!("😀" > "\u{ffff}");
    assert_eq!(
        compare_segments(&["😀".to_owned()], &["\u{ffff}".to_owned()]),
        Ordering::Less
    );
    assert_eq!(
        compare_segments(&["a".to_owned()], &["a".to_owned(), "b".to_owned()]),
        Ordering::Less
    );
    assert_eq!(
        compare_segments(
            &["a".to_owned(), "b".to_owned()],
            &["a".to_owned(), "c".to_owned()]
        ),
        Ordering::Less
    );
    assert_eq!(
        compare_segments(&["ab".to_owned()], &["a".to_owned()]),
        Ordering::Greater
    );
}
