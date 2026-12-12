//! Verify offline rekey independently of the optional Unix Vault bridge.

use std::path::Path;
use std::process::Output;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::process::Command;
use uuid::Uuid;
use zeroize::Zeroizing;

use peri_swarm::bootstrap::STATE_STORE_ENV;
use peri_swarm::config::VaultConfig;
use peri_swarm::store::SwarmStateStore;
use peri_swarm::vaults::model::{EnvironmentVariableAuth, Metadata, Networking, SecretValue};
use peri_swarm::vaults::{VaultError, VaultService};

use crate::state_store_support::{
    connect, quote, required_env_strict, state_store_config, workspace,
};

const ENABLED: &str = "PERI_SWARM_VAULTS_ENABLED";
const KEY: &str = "PERI_SWARM_VAULT_KEY";
const NEXT_ENV: &str = "PERI_SWARM_VAULT_NEXT_KEY_ENV";
const NEXT: &str = "PERI_TEST_VAULT_NEXT";

enum Verification {
    Offline,
    #[cfg(unix)]
    Gateway(String),
}

#[cfg(unix)]
#[tokio::test]
async fn binary_rejects_mismatched_startup_and_rekeys_with_only_the_state_store() {
    let Some((session, state)) = crate::state_store_support::required_env() else {
        return;
    };
    rekey_scenario(&state, Verification::Gateway(session)).await;
}

#[tokio::test]
#[ignore = "requires two PostgreSQL databases"]
async fn offline_cli_rejects_wrong_key_then_rotates_and_verifies_credentials() {
    let (_, state) = required_env_strict();
    rekey_scenario(&state, Verification::Offline).await;
}

async fn rekey_scenario(state_dsn: &str, verification: Verification) {
    let (_temp, home, _) = workspace();
    let admin = connect(state_dsn).await;
    let schema = format!("vault_cli_it_{}", Uuid::new_v4().simple());
    let quoted = quote(&schema);
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {quoted}")))
        .execute(&admin)
        .await
        .expect("建立独立测试 schema");
    let mut state_dsn = url::Url::parse(state_dsn).expect("本地状态库地址");
    state_dsn
        .query_pairs_mut()
        .append_pair("options", &format!("-c search_path={schema}"));
    let store = Arc::new(
        SwarmStateStore::open(&state_store_config(state_dsn.as_str()))
            .await
            .expect("打开独立状态库"),
    );
    let old = fresh_key();
    let next = fresh_key();
    let old_config = vault_config(&old);
    let next_config = vault_config(&next);
    let old_key = old_config.key().expect("当前 key");
    let next_key = next_config.key().expect("下一把 key");
    let service = VaultService::new(store.clone(), Some(old_key.clone()));
    let vault = service
        .create_vault(None, Metadata::new())
        .await
        .expect("预置 Vault");
    let credential = service
        .create_credential(
            &vault.id,
            "provider".into(),
            Metadata::new(),
            EnvironmentVariableAuth {
                secret_name: "APP_CREDENTIAL".into(),
                networking: Networking::Unrestricted,
                secret_value: SecretValue::new(Uuid::new_v4().simple().to_string())
                    .expect("一次性测试数据"),
            },
        )
        .await
        .expect("预置凭据");

    assert_eq!(
        store.verify_vault_key(next_key).await,
        Err(VaultError::KeyUnavailable)
    );
    let rejected = match verification {
        #[cfg(unix)]
        Verification::Gateway(session) => {
            gateway::reject(&home, &session, state_dsn.as_str(), next.as_str()).await
        }
        Verification::Offline => {
            let rejected = rekey(&home, state_dsn.as_str(), next.as_str(), old.as_str()).await;
            assert_eq!(rejected.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&rejected.stderr)
                .contains("configured current key does not match the store"));
            rejected
        }
    };
    store
        .verify_vault_key(old_key)
        .await
        .expect("wrong key left the store intact");
    let rekey = rekey(&home, state_dsn.as_str(), old.as_str(), next.as_str()).await;
    assert_eq!(rekey.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&rekey.stderr).contains("Vault 密文换钥已确认"));
    for output in [&rejected, &rekey] {
        for bytes in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(bytes);
            assert!(!text.contains(old.as_str()) && !text.contains(next.as_str()));
        }
    }
    assert_eq!(
        store.verify_vault_key(old_key).await,
        Err(VaultError::KeyUnavailable)
    );
    store
        .verify_vault_key(next_key)
        .await
        .expect("只接受新 key");
    let new_service = VaultService::new(store.clone(), Some(next_key.clone()));
    assert_eq!(
        new_service
            .get_credential(&vault.id, &credential.id)
            .await
            .expect("公共投影"),
        credential
    );
    store.close().await.expect("关闭状态库");
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {quoted} CASCADE")))
        .execute(&admin)
        .await
        .expect("移除本用例的独立 schema");
    admin.close().await;
}

async fn rekey(home: &Path, state: &str, current: &str, next: &str) -> Output {
    outcome(binary(home).arg("vault-rekey").envs([
        (STATE_STORE_ENV, state),
        (KEY, current),
        (NEXT_ENV, NEXT),
        (NEXT, next),
    ]))
    .await
}

#[cfg(unix)]
#[path = "../support/vault_socket.rs"]
mod vault_socket;

#[cfg(unix)]
mod gateway {
    use super::*;
    use crate::state_store_support::MACHINE_ID;
    use axum::{http::HeaderMap, routing::get, Json, Router};
    use peri_sandbox_protocol::{
        SRT_FINGERPRINT, SRT_VERSION, VAULT_SOCKET_ENV, VAULT_VERSION, VAULT_VERSION_HEADER,
    };
    use peri_swarm::bootstrap::{MACHINE_ID_ENV, SESSION_STORE_ENV};
    use peri_swarm::config::{
        API_KEY_ENV, BIND_ENV, SANDBOX_BASE_URL_ENV, SANDBOX_TOKEN_ENV, WORKSPACE_ROOT_ENV,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(super) async fn reject(
        home: &Path,
        session_dsn: &str,
        state_dsn: &str,
        next: &str,
    ) -> Output {
        // Reach the real database key check through the normal startup gates.
        let (dir, socket, listener) = vault_socket::private_socket();
        let key_file = dir.path().canonicalize().unwrap().join("key.pem");
        let cert_file = key_file.with_file_name("cert.pem");
        let pem = outcome(
            Command::new("openssl")
                .args([
                    "req",
                    "-x509",
                    "-newkey",
                    "rsa:2048",
                    "-nodes",
                    "-days",
                    "1",
                    "-subj",
                    "/CN=localhost",
                    "-keyout",
                ])
                .arg(&key_file)
                .arg("-out")
                .arg(&cert_file)
                .kill_on_drop(true),
        )
        .await;
        assert!(
            pem.status.success(),
            "generate temporary Vault server certificate"
        );
        let bearer = Uuid::new_v4().simple().to_string();
        let calls = Arc::new(AtomicUsize::new(0));
        let router = vault_probe(&bearer, Arc::clone(&calls));
        let bridge = tokio::spawn(async move { axum::serve(listener, router).await });
        let rejected = outcome(
            binary(home)
                .arg("--mini")
                .env("PERI_SWARM_VAULT_TLS_CERT_FILE", &cert_file)
                .env("PERI_SWARM_VAULT_TLS_KEY_FILE", &key_file)
                .env(VAULT_SOCKET_ENV, &socket)
                .envs([
                    (BIND_ENV, "127.0.0.1:0"),
                    (SANDBOX_BASE_URL_ENV, "http://127.0.0.1:9"),
                    (SANDBOX_TOKEN_ENV, bearer.as_str()),
                    (SESSION_STORE_ENV, session_dsn),
                    (STATE_STORE_ENV, state_dsn),
                    (MACHINE_ID_ENV, MACHINE_ID),
                    (WORKSPACE_ROOT_ENV, home.to_str().expect("UTF-8 工作区")),
                    (ENABLED, "true"),
                    (KEY, next),
                ])
                .env(API_KEY_ENV, Uuid::new_v4().simple().to_string()),
        )
        .await;
        bridge.abort();
        let _ = bridge.await;
        assert_eq!(calls.load(Ordering::SeqCst), 1, "authenticated Vault probe");
        assert_eq!(rejected.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&rejected.stderr)
            .contains("cannot open the swarm state store: vault key unavailable"));

        for bytes in [&rejected.stdout, &rejected.stderr] {
            assert!(!String::from_utf8_lossy(bytes).contains(&bearer));
        }
        rejected
    }

    fn vault_probe(bearer: &str, calls: Arc<AtomicUsize>) -> Router {
        let expected = format!("Bearer {bearer}");
        let probe = move |headers: HeaderMap| async move {
            assert!(headers
                .get("authorization")
                .is_some_and(|h| h == expected.as_str()));
            assert_eq!(headers[VAULT_VERSION_HEADER], VAULT_VERSION.to_string());
            calls.fetch_add(1, Ordering::SeqCst);
            Json(serde_json::json!({
                "vault_runtime": VAULT_VERSION, "bootId": format!("boot_{}", "a".repeat(32)),
                "fenceEpoch": 0, "available": true, "provider": "linux-process-group",
                "providerSupported": true, "bootConfirmed": true,
                "srt": { "available": true, "version": SRT_VERSION, "fingerprint": SRT_FINGERPRINT }
            }))
        };
        Router::new().route("/internal/v1/vault-runtime", get(probe))
    }
}

fn binary(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_peri-swarm"));
    command.env_clear().current_dir(home).kill_on_drop(true);
    for name in [
        "HOME",
        "USERPROFILE",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
    ] {
        command.env(name, home);
    }
    command
}

async fn outcome(command: &mut Command) -> Output {
    tokio::time::timeout(Duration::from_secs(45), command.output())
        .await
        .expect("测试子进程未在预算内退出")
        .expect("运行测试二进制")
}

fn fresh_key() -> Zeroizing<String> {
    let mut bytes = Zeroizing::new([0_u8; 32]);
    SystemRandom::new()
        .fill(bytes.as_mut())
        .expect("生成一次性测试数据");
    Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_ref()))
}

fn vault_config(encoded: &str) -> VaultConfig {
    VaultConfig::from_env_map(&|name| match name {
        ENABLED => Some("true".into()),
        KEY => Some(encoded.to_owned()),
        _ => None,
    })
    .expect("装载一次性测试数据")
}
