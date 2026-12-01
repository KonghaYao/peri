use serde_json::{json, Map};
use zeroize::Zeroizing;

use super::*;

#[test]
fn names_are_trimmed_then_bounded_in_utf8_bytes() {
    let boundary = "é".repeat(128);
    assert_eq!(name(&format!("  {boundary}　")).expect("名称"), boundary);
    for invalid in [
        String::new(),
        " \t".into(),
        format!("{boundary}x"),
        "a\0b".into(),
    ] {
        assert_eq!(name(&invalid), Err(VaultError::Invalid("name")));
    }
}

#[test]
fn metadata_is_a_bounded_string_object_and_rejects_nul() {
    let key = "名".repeat(MAX_METADATA_KEY_CHARS);
    let value = "值".repeat(MAX_METADATA_VALUE_CHARS);
    assert_eq!(
        metadata(json!({(key.clone()): value.clone()})),
        Ok(Metadata::from([(key, value)]))
    );
    let too_many: Map<_, _> = (0..=MAX_METADATA_PAIRS)
        .map(|i| (format!("k{i}"), json!("")))
        .collect();
    for invalid in [
        json!(null),
        json!([]),
        json!({"k": 1}),
        json!({"k": null}),
        json!({"": "v"}),
        json!({"k\0": "v"}),
        json!({"k": "v\0"}),
        json!({("k".repeat(MAX_METADATA_KEY_CHARS + 1)): "v"}),
        json!({"k": "值".repeat(MAX_METADATA_VALUE_CHARS + 1)}),
        Value::Object(too_many),
    ] {
        assert_eq!(metadata(invalid), Err(VaultError::Invalid("metadata")));
    }
}

#[test]
fn secret_names_are_ascii_and_exclude_runner_proxy_ca_and_object_names() {
    for valid in ["_X", "APP_123", &"A".repeat(MAX_SECRET_NAME_BYTES)] {
        assert_eq!(secret_name(valid), Ok(()));
    }
    for invalid in [
        "",
        "4APP",
        "APP-KEY",
        "应用",
        "PERI_OTHER",
        "codex_home",
        "http_proxy",
        "SSL_CERT_FILE",
        "node_extra_ca_certs",
        "CURL_CA_BUNDLE",
        "No_Proxy",
        "PATH",
        "HOME",
        "TMPDIR",
        "Ld_PRELOAD",
        "dyld_insert_libraries",
        "PYTHONPATH",
        "__proto__",
        "constructor",
        "prototype",
        &"A".repeat(MAX_SECRET_NAME_BYTES + 1),
    ] {
        assert_eq!(
            secret_name(invalid),
            Err(VaultError::Invalid("auth.secret_name")),
            "{invalid}"
        );
    }
}

#[test]
fn secret_values_are_bounded_printable_ascii_without_edge_spaces() {
    let at_limit = Zeroizing::new(vec![b'A'; MAX_SECRET_BYTES]);
    assert_eq!(secret_value(&at_limit), Ok(()));
    let oversized = Zeroizing::new(vec![b'A'; MAX_SECRET_BYTES + 1]);
    assert_eq!(
        secret_value(&oversized),
        Err(VaultError::Invalid("auth.secret_value"))
    );
    assert_eq!(
        secret_value(&[]),
        Err(VaultError::Invalid("auth.secret_value"))
    );
    for byte in [0, 10, 13, 31, 127, 128, 255] {
        let invalid = Zeroizing::new([b'A', byte, b'A']);
        assert_eq!(
            secret_value(invalid.as_ref()),
            Err(VaultError::Invalid("auth.secret_value"))
        );
    }
    for edge in [0, 2] {
        let mut value = Zeroizing::new(*b"A A");
        assert_eq!(secret_value(value.as_ref()), Ok(()));
        value[edge] = b' ';
        assert_eq!(
            secret_value(value.as_ref()),
            Err(VaultError::Invalid("auth.secret_value"))
        );
    }
}

#[test]
fn exact_hosts_are_ascii_normalized_sorted_and_unique() {
    fn limited(hosts: &[&str]) -> Networking {
        Networking::Limited {
            allowed_hosts: hosts.iter().map(|value| (*value).into()).collect(),
        }
    }
    assert_eq!(
        networking(limited(&["Z.Example.TEST", "a.example.test", "192.0.2.1"])),
        Ok(limited(&["192.0.2.1", "a.example.test", "z.example.test"]))
    );
    let wrong = VaultError::Invalid("auth.networking.allowed_hosts");
    assert_eq!(networking(limited(&[])), Err(wrong));
    assert_eq!(
        networking(limited(&["A.example.test", "a.example.test"])),
        Err(wrong)
    );
    for invalid in [
        "*.example.test",
        "https://a.example.test",
        "a.example.test.",
        "a.example.test:443",
        "a.example.test/x",
        "[::1]",
        "::1",
        "a..test",
        "-a.test",
        "a-.test",
        "01.2.3.4",
        "127.1",
        " a.test",
        "a_test",
        "例.test",
        "a\0.test",
    ] {
        assert_eq!(networking(limited(&[invalid])), Err(wrong), "{invalid}");
    }
    let at_limit = (0..MAX_ALLOWED_HOSTS)
        .map(|i| format!("h{i}.test"))
        .collect::<Vec<_>>();
    assert!(networking(Networking::Limited {
        allowed_hosts: at_limit.clone()
    })
    .is_ok());
    assert_eq!(
        networking(Networking::Limited {
            allowed_hosts: [at_limit, vec!["extra.test".into()]].concat()
        }),
        Err(wrong)
    );
}

#[test]
fn unrestricted_mount_preflight_requires_explicit_nonempty_domains() {
    let unrestricted = Networking::Unrestricted;
    let error = VaultError::Invalid("environment.network.allowed_domains");
    assert_eq!(validate_mount_network(&unrestricted, None), Err(error));
    assert_eq!(validate_mount_network(&unrestricted, Some(&[])), Err(error));
    let mut domains = (0..MAX_ALLOWED_DOMAINS)
        .map(|i| format!("h{i}.example.test"))
        .collect::<Vec<_>>();
    assert_eq!(
        validate_mount_network(&unrestricted, Some(&domains)),
        Ok(())
    );
    domains.push("extra.example.test".into());
    assert_eq!(
        validate_mount_network(&unrestricted, Some(&domains)),
        Err(error)
    );
}

#[test]
fn resource_ids_use_canonical_uuidv7_and_mounts_are_sets() {
    let first = issue_id("vault_");
    let second = issue_id("vault_");
    assert_eq!(vault_id(&first), Ok(()));
    assert_eq!(credential_id(&issue_id("cred_")), Ok(()));
    assert_eq!(
        vault_id(&first.to_ascii_uppercase()),
        Err(VaultError::Invalid("vault_id"))
    );
    assert_eq!(
        vault_id(&format!("vault_{}", Uuid::new_v4())),
        Err(VaultError::Invalid("vault_id"))
    );
    assert_eq!(
        mount_vault_ids(vec![second.clone(), first.clone()]),
        Ok(vec![first.clone(), second])
    );
    assert_eq!(
        mount_vault_ids(vec![first.clone(), first]),
        Err(VaultError::Invalid("vault_ids"))
    );
}
