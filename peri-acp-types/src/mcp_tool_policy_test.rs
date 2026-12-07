//! `ToolAllowlist` 的形状矩阵（design D1/D7 #3/#14）。

use serde_json::json;

use super::{
    ToolAllowlist, ToolAllowlistError, MAX_ALLOWED_TOOL_NAMES, MAX_TOOL_NAME_BYTES,
    TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE,
};

fn expect_error(value: &serde_json::Value) -> ToolAllowlistError {
    ToolAllowlist::parse(value).expect_err("declaration must be rejected")
}

fn names(value: &serde_json::Value) -> Vec<String> {
    ToolAllowlist::parse(value)
        .expect("declaration must parse")
        .expect("declaration must narrow")
        .declared_names()
        .expect("narrowing policy has names")
        .iter()
        .cloned()
        .collect()
}

#[test]
fn empty_array_denies_every_tool() {
    let policy = ToolAllowlist::parse(&json!([]))
        .expect("parse")
        .expect("`[]` is a narrowing policy");
    assert!(policy.denies_all());
    assert!(!policy.admits("lookup"));
    assert_eq!(
        policy.declared_names().map(std::collections::BTreeSet::len),
        Some(0)
    );
}

#[test]
fn names_are_admitted_by_exact_bytes() {
    let policy = ToolAllowlist::parse(&json!(["lookup", "search.v2"]))
        .expect("parse")
        .expect("narrowing policy");
    assert!(policy.admits("lookup"));
    assert!(policy.admits("search.v2"));
    assert!(!policy.admits("Lookup"), "大小写不折叠");
    assert!(!policy.admits("mcp__alpha__lookup"), "不接受 effective 名");
    assert!(!policy.denies_all());
}

#[test]
fn duplicate_names_collapse_without_error() {
    assert_eq!(names(&json!(["a", "a", "b"])), vec!["a", "b"]);
}

#[test]
fn non_string_elements_name_their_index() {
    let failure = expect_error(&json!(["a", 1]));
    assert_eq!(failure.path, "[1]");
    assert_eq!(failure.reason, "tool_name_not_a_string");
    assert_eq!(expect_error(&json!([true])).path, "[0]");
}

#[test]
fn empty_and_blank_names_are_rejected() {
    for value in [json!([""]), json!(["  "])] {
        let failure = expect_error(&value);
        assert_eq!(failure.path, "[0]");
        assert_eq!(failure.reason, "tool_name_empty");
    }
}

#[test]
fn overlong_and_too_many_names_are_rejected() {
    let long = "x".repeat(MAX_TOOL_NAME_BYTES + 1);
    assert_eq!(expect_error(&json!([long])).reason, "tool_name_too_long");
    let exact = "x".repeat(MAX_TOOL_NAME_BYTES);
    assert!(ToolAllowlist::parse(&json!([exact])).is_ok());

    let count = serde_json::Value::Array(
        (0..=MAX_ALLOWED_TOOL_NAMES)
            .map(|index| json!(format!("tool-{index}")))
            .collect(),
    );
    let failure = expect_error(&count);
    assert_eq!(failure.reason, "too_many_names");
    assert_eq!(failure.path, "");
}

#[test]
fn empty_object_and_read_only_false_do_not_narrow() {
    for value in [
        json!({}),
        json!({"read_only": false}),
        json!({"tool_names": null}),
        json!({"read_only": false, "tool_names": null}),
    ] {
        assert_eq!(
            ToolAllowlist::parse(&value),
            Ok(None),
            "declaration must not produce a policy: {value}"
        );
    }
}

#[test]
fn object_tool_names_are_equivalent_to_the_array_form() {
    assert_eq!(names(&json!({"tool_names": ["a", "b"]})), vec!["a", "b"]);
    assert_eq!(names(&json!({"tool_names": []})), Vec::<String>::new());
    let policy = ToolAllowlist::parse(&json!({"tool_names": [], "read_only": false}))
        .unwrap()
        .unwrap();
    assert!(policy.denies_all());
}

#[test]
fn read_only_true_is_rejected_even_with_names() {
    let failure = expect_error(&json!({"read_only": true}));
    assert_eq!(failure.path, "read_only");
    assert_eq!(failure.reason, TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE);

    let failure = expect_error(&json!({"read_only": true, "tool_names": ["a"]}));
    assert_eq!(failure.path, "read_only");
    assert_eq!(failure.reason, TOOL_ALLOWLIST_REASON_READ_ONLY_UNAVAILABLE);
}

#[test]
fn wrongly_typed_object_fields_are_rejected() {
    let failure = expect_error(&json!({"read_only": "yes"}));
    assert_eq!(failure.path, "read_only");
    assert_eq!(failure.reason, "read_only_not_a_boolean");

    let failure = expect_error(&json!({"tool_names": "a"}));
    assert_eq!(failure.path, "tool_names");
    assert_eq!(failure.reason, "tool_names_not_an_array");
}

#[test]
fn unknown_object_keys_name_the_key() {
    let failure = expect_error(&json!({"mode": "filter"}));
    assert_eq!(failure.path, "mode");
    assert_eq!(failure.reason, "unknown_key");

    let failure = expect_error(&json!({"tool_names": ["a"], "zeta": 1}));
    assert_eq!(failure.path, "zeta");
    assert_eq!(failure.reason, "unknown_key");
}

#[test]
fn scalars_are_not_array_or_object() {
    for value in [json!("read"), json!(1), json!(true)] {
        let failure = expect_error(&value);
        assert_eq!(failure.path, "");
        assert_eq!(failure.reason, "not_array_or_object");
    }
}

#[test]
fn null_is_the_same_as_an_absent_declaration() {
    assert_eq!(ToolAllowlist::parse(&json!(null)), Ok(None));
}
