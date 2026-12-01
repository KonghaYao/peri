use std::path::Path;
use std::process::Output;
use std::sync::Arc;
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::process::Command;
use uuid::Uuid;
use zeroize::Zeroizing;

use peri_swarm::bootstrap::{MACHINE_ID_ENV, SESSION_STORE_ENV, STATE_STORE_ENV};
use peri_swarm::config::{VaultConfig, API_KEY_ENV, WORKSPACE_ROOT_ENV};
use peri_swarm::store::SwarmStateStore;
use peri_swarm::vaults::model::{EnvironmentVariableAuth, Metadata, Networking, SecretValue};
use peri_swarm::vaults::{VaultError, VaultService};

use crate::state_store_support::{
    connect, quote, required_env, state_store_config, workspace, MACHINE_ID,
};

#[cfg(unix)]
mod production;

const ENABLED: &str = "PERI_SWARM_VAULTS_ENABLED";
const KEY: &str = "PERI_SWARM_VAULT_KEY";
const NEXT_ENV: &str = "PERI_SWARM_VAULT_NEXT_KEY_ENV";
const NEXT: &str = "PERI_TEST_VAULT_NEXT";

#[tokio::test]
async fn binary_rejects_mismatched_startup_and_rekeys_with_only_the_state_store() {
    let Some((session_dsn, state_dsn)) = required_env() else {
        return;
    };
    let (_temp, home, _) = workspace();
    let admin = connect(&state_dsn).await;
    let schema = format!("vault_cli_it_{}", Uuid::new_v4().simple());
    let quoted = quote(&schema);
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {quoted}")))
        .execute(&admin)
        .await
        .expect("建立独立测试 schema");
    let mut state_dsn = url::Url::parse(&state_dsn).expect("本地状态库地址");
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

    let rejected = outcome(
        binary(&home)
            .envs([
                (SESSION_STORE_ENV, session_dsn.as_str()),
                (STATE_STORE_ENV, state_dsn.as_str()),
                (MACHINE_ID_ENV, MACHINE_ID),
                (WORKSPACE_ROOT_ENV, home.to_str().expect("UTF-8 工作区")),
                (ENABLED, "true"),
                (KEY, next.as_str()),
            ])
            .env(API_KEY_ENV, Uuid::new_v4().simple().to_string()),
    )
    .await;
    assert_eq!(rejected.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&rejected.stderr)
        .contains("cannot open the swarm state store: vault key unavailable"));

    let rekey = outcome(binary(&home).arg("vault-rekey").envs([
        (STATE_STORE_ENV, state_dsn.as_str()),
        (KEY, old.as_str()),
        (NEXT_ENV, NEXT),
        (NEXT, next.as_str()),
    ]))
    .await;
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
