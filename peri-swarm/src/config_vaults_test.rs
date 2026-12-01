use std::cell::Cell;

use super::*;
use crate::vaults::test_support::fresh_key_env;

#[test]
fn default_and_explicit_off_never_read_the_target_value() {
    for (flag, selector, expected) in [
        (None, None, DEFAULT_KEY_ENV),
        (Some("false"), Some("APP_VAULT_KEY"), "APP_VAULT_KEY"),
        (Some("false"), Some("invalid-selector"), DEFAULT_KEY_ENV),
    ] {
        let parsed = VaultConfig::from_env_map(&|name| match name {
            ENABLED_ENV => flag.map(str::to_owned),
            KEY_ENV => selector.map(str::to_owned),
            _ => panic!("关闭不读目标变量的值"),
        })
        .expect("禁用配置");
        assert!(parsed.key().is_none());
        assert_eq!(parsed.key_env_name(), Some(expected));
    }
}

#[test]
fn enabled_reads_only_the_selected_key_once() {
    let encoded = fresh_key_env();
    for (selector, target) in [
        (None, DEFAULT_KEY_ENV),
        (Some("APP_VAULT_KEY"), "APP_VAULT_KEY"),
    ] {
        let reads = Cell::new(0);
        let config = VaultConfig::from_env_map(&|name| match name {
            ENABLED_ENV => Some("true".into()),
            KEY_ENV => selector.map(str::to_owned),
            name if name == target => {
                reads.set(reads.get() + 1);
                Some((*encoded).clone())
            }
            _ => panic!("读取了合同之外的配置"),
        })
        .expect("启用配置");
        assert_eq!(reads.get(), 1);
        assert_eq!(config.key_env_name(), Some(target));
        assert_eq!(format!("{config:?}"), "VaultConfig { enabled: true }");
        assert_eq!(
            format!("{:?}", config.key().expect("配置了 key")),
            "VaultKey(<opaque>)"
        );
    }
}

#[test]
fn missing_invalid_and_noncanonical_key_fail_closed() {
    let encoded = fresh_key_env();
    let mut tail_bits = Zeroizing::new((*encoded).clone());
    // 32-byte 输入最后一个 base64url 量子有 2 个未使用位。只改这些位。
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let last = tail_bits.pop().expect("base64url 最后一位");
    let index = alphabet
        .iter()
        .position(|b| char::from(*b) == last)
        .expect("字母表");
    tail_bits.push(char::from(alphabet[index | 1]));
    let mut padded = Zeroizing::new((*encoded).clone());
    padded.push('=');
    let mut space = Zeroizing::new((*encoded).clone());
    space.insert(0, ' ');
    for invalid in [
        None,
        Some(Zeroizing::new(String::new())),
        Some(padded),
        Some(space),
        Some(tail_bits),
    ] {
        let error = VaultConfig::from_env_map(&|name| match name {
            ENABLED_ENV => Some("1".into()),
            DEFAULT_KEY_ENV => invalid.as_ref().map(|value| (**value).clone()),
            _ => None,
        })
        .expect_err("非法 key 不可启用");
        assert!(matches!(
            error,
            ConfigError::Invalid {
                variable: KEY_ENV,
                ..
            }
        ));
    }
}

#[test]
fn rekey_requires_distinct_selectors_and_reads_without_feature_switch() {
    let current = fresh_key_env();
    let next = fresh_key_env();
    let (old, new) = load_rekey_keys(&|name| match name {
        KEY_ENV => None,
        NEXT_KEY_ENV => Some("APP_NEXT_KEY".into()),
        DEFAULT_KEY_ENV => Some((*current).clone()),
        "APP_NEXT_KEY" => Some((*next).clone()),
        _ => panic!("维护命令查了非密钥配置"),
    })
    .expect("读取维护配置");
    assert!(old.id() != new.id());
    let error = load_rekey_keys(&|name| (name == NEXT_KEY_ENV).then(|| DEFAULT_KEY_ENV.into()))
        .expect_err("不能把同一变量用于当前和下一把 key");
    assert!(matches!(
        error,
        ConfigError::Invalid {
            variable: NEXT_KEY_ENV,
            ..
        }
    ));
}
