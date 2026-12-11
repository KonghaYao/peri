//! slash token 识别与补全替换。

use super::*;

#[test]
fn test_apply_slash_selection_replaces_only_current_token() {
    let mut s = TextAreaState::default();
    s.insert_str("run /hel after");
    s.cursor = 8;
    super::apply_slash_selection(&mut s, "help");
    assert_eq!(s.text, "run /help  after");
    assert_eq!(s.cursor, 10);
}

#[test]
fn test_apply_slash_selection_preserves_cjk_before_token() {
    let mut s = TextAreaState::default();
    s.insert_str("你好 /he 后面");
    s.cursor = 6;
    super::apply_slash_selection(&mut s, "help");
    assert_eq!(s.text, "你好 /help  后面");
    assert_eq!(s.cursor, 9);
}

#[test]
fn test_detect_slash_token_rejects_path_or_comment() {
    assert!(super::detect_slash_token("src/foo", 7).is_none());
    assert!(super::detect_slash_token("//", 2).is_none());
}

#[test]
fn test_detect_slash_token_accepts_line_start() {
    assert_eq!(
        super::detect_slash_token("hello\n/com", 10),
        Some(("com".to_string(), 6))
    );
}
