use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::rand::{SecureRandom, SystemRandom};
use zeroize::Zeroizing;

use super::crypto::VaultKey;
use super::model::{EnvironmentVariableAuth, Networking, SecretValue};

pub(crate) fn fresh_key_env() -> Zeroizing<String> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .expect("生成一次性测试数据");
    Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_ref()))
}

pub(crate) fn fresh_key() -> VaultKey {
    VaultKey::parse(fresh_key_env()).expect("解析一次性测试数据")
}

pub(crate) fn secret_value() -> SecretValue {
    SecretValue::new(uuid::Uuid::new_v4().simple().to_string()).expect("构造一次性测试数据")
}

pub(crate) fn secrets_match(left: &SecretValue, right: &SecretValue) -> bool {
    *left.0 == *right.0
}

pub(crate) fn environment_auth() -> EnvironmentVariableAuth {
    EnvironmentVariableAuth {
        secret_name: "APP_CREDENTIAL".into(),
        networking: Networking::Limited {
            allowed_hosts: vec!["service.example.test".into()],
        },
        secret_value: secret_value(),
    }
}

pub(crate) fn manifest() -> Zeroizing<Vec<u8>> {
    Zeroizing::new(uuid::Uuid::new_v4().as_bytes().to_vec())
}
