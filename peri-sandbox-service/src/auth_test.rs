use super::*;

/// 消息里点名的变量；测试只断言“点名而不回显”。
const TOKEN_ENV_LABEL: &str = "PERI_SWARM_BUN_TOKEN";

#[test]
fn accepts_exact_bearer() {
    let token = ExpectedToken::new("s3cret").unwrap();
    assert!(token.matches(Some("Bearer s3cret")));
}

#[test]
fn rejects_missing_header_and_wrong_scheme() {
    let token = ExpectedToken::new("s3cret").unwrap();
    assert!(!token.matches(None));
    assert!(!token.matches(Some("s3cret")));
    assert!(!token.matches(Some("bearer s3cret")));
    assert!(!token.matches(Some("Basic s3cret")));
    // Bun 的 `startsWith('Bearer ')` 不接受多余空格。
    assert!(!token.matches(Some("Bearer  s3cret")));
}

#[test]
fn rejects_prefix_and_length_mismatch() {
    let token = ExpectedToken::new("s3cret").unwrap();
    assert!(!token.matches(Some("Bearer s3cre")));
    assert!(!token.matches(Some("Bearer s3crets")));
    assert!(!token.matches(Some("Bearer ")));
    assert!(!token.matches(Some("Bearer s3cres")));
}

#[test]
fn token_must_be_non_empty_without_whitespace() {
    for invalid in ["", "two words", "tab\there", "line\nbreak"] {
        let error = ExpectedToken::new(invalid).unwrap_err();
        assert_eq!(error.code(), crate::errors::ErrorCode::InvalidConfig);
        // 消息点名变量与规则，但不回显取值。
        assert!(error.message().contains(TOKEN_ENV_LABEL));
        if !invalid.is_empty() {
            assert!(!error.message().contains(invalid));
        }
    }
}

#[test]
fn env_value_none_is_absent_token() {
    assert!(ExpectedToken::from_env_value(None).unwrap().is_none());
    assert!(ExpectedToken::from_env_value(Some("token"))
        .unwrap()
        .is_some());
    assert!(ExpectedToken::from_env_value(Some("")).is_err());
}

#[test]
fn debug_does_not_leak_the_token() {
    let token = ExpectedToken::new("s3cret").unwrap();
    assert_eq!(format!("{token:?}"), "ExpectedToken(<redacted>)");
}
