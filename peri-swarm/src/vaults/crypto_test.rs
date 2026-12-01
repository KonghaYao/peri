use ring::digest::digest;

use super::*;
use crate::vaults::model::{CredentialAuth, CredentialObject, Networking, VaultCredential};
use crate::vaults::test_support::{fresh_key, manifest, secret_value, secrets_match};

const VAULT_ID: &str = "vault_01890abc-def0-7123-8234-56789abcdef0";
const CREDENTIAL_ID: &str = "cred_01890abc-def1-7123-8234-56789abcdef0";
const PUBLIC_AAD_MARKER: &str = "0123456789abcdef0123456789abcdef";

fn descriptor() -> CredentialDescriptor {
    CredentialDescriptor {
        public: VaultCredential {
            id: CREDENTIAL_ID.into(),
            object: CredentialObject::Credential,
            vault_id: VAULT_ID.into(),
            created_at: 11,
            updated_at: 12,
            name: "example".into(),
            metadata: Default::default(),
            auth: CredentialAuth::EnvironmentVariable {
                secret_name: "APP_CREDENTIAL".into(),
                networking: Networking::Limited {
                    allowed_hosts: vec!["a.example.test".into(), "z.example.test".into()],
                },
            },
        },
        secret_revision: 3,
    }
}

fn mount() -> (Mount, MountIdentity) {
    (
        Mount {
            logical_id: "logical".into(),
            generation: 9,
            vault_ids: vec![VAULT_ID.into()],
            allowed_domains: Some(vec!["a.example.test".into()]),
        },
        MountIdentity {
            root_session_id: "root".into(),
            logical_env_id: "env_vlt_example".into(),
            sandbox_id: "sandbox".into(),
            workspace_path: "/workspace".into(),
        },
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn credential_aad_has_a_stable_v1_encoding() {
    let aad = credential_aad(PUBLIC_AAD_MARKER, &descriptor()).expect("凭据 AAD");
    assert_eq!(
        hex(&aad),
        concat!(
            "0000001b706572692e737761726d2e7661756c742e63726564656e7469616c0000000200",
            "010000002030313233343536373839616263646566303132333435363738396162636465",
            "660000002a7661756c745f30313839306162632d646566302d373132332d383233342d35",
            "363738396162636465663000000029637265645f30313839306162632d646566312d3731",
            "32332d383233342d35363738396162636465663000000014656e7669726f6e6d656e745f",
            "7661726961626c650000000800000000000000030000000e4150505f43524544454e5449",
            "414c000000076c696d6974656400000028000000020000000e612e6578616d706c652e74",
            "6573740000000e7a2e6578616d706c652e74657374",
        )
    );
}

#[test]
fn mount_aad_has_a_stable_v1_encoding_with_or_without_domains() {
    let (mut mount, identity) = mount();
    let prefix = concat!(
        "00000016706572692e737761726d2e7661756c742e6d6f756e7400000002000100000020",
        "303132333435363738396162636465663031323334353637383961626364656600000007",
        "6c6f676963616c00000004726f6f740000000f656e765f766c745f6578616d706c650000",
        "000773616e64626f7800000008000000000000000900000032000000010000002a766175",
        "6c745f30313839306162632d646566302d373132332d383233342d353637383961626364656630",
    );
    for suffix in [
        "0000001701000000010000000e612e6578616d706c652e74657374",
        "0000000100",
    ] {
        let aad = mount_aad(PUBLIC_AAD_MARKER, &mount, &identity).expect("挂载 AAD");
        assert_eq!(hex(&aad), format!("{prefix}{suffix}"));
        mount.allowed_domains = None;
    }
}

#[test]
fn aes256_gcm_matches_the_public_algorithm_vector() {
    // 公开算法向量；这里没有应用主密钥或可用凭据。
    let hash = digest(&SHA256, b"public test vector");
    let mut input = Zeroizing::new([0_u8; KEY_BYTES]);
    input.copy_from_slice(hash.as_ref());
    let key = VaultKey::from_raw(input);
    let row = key
        .seal_with(b"public AAD", b"public AES input", MAX_SECRET_BYTES, |_| {
            Ok(())
        })
        .expect("公开算法向量");
    assert!(
        hex(&row.ciphertext) == "8a07a66904a0f5a60e22074119f3af900922e6b22dac7d436e02ea9941a4d49b"
    );
}

#[test]
fn credential_aead_rejects_wrong_identity_plan_and_envelope() {
    let key = fresh_key();
    let secret = secret_value();
    let original = key
        .seal_credential(descriptor(), &secret)
        .expect("密封凭据");
    let opened = key.open_credential(&original).expect("打开有效凭据");
    assert!(secrets_match(&secret, &opened));
    let same_fields = key
        .seal_credential(descriptor(), &secret)
        .expect("再次密封");
    assert!(original.sealed.nonce != same_fields.sealed.nonce);

    let mutations: [fn(&mut SealedCredential); 10] = [
        |row| row.descriptor.public.vault_id = validation::issue_id("vault_"),
        |row| row.descriptor.public.id = validation::issue_id("cred_"),
        |row| row.descriptor.secret_revision += 1,
        |row| {
            row.descriptor.public.auth = CredentialAuth::EnvironmentVariable {
                secret_name: "OTHER_APP_CREDENTIAL".into(),
                networking: row.descriptor.public.auth.environment().1.clone(),
            }
        },
        |row| {
            row.descriptor.public.auth = CredentialAuth::EnvironmentVariable {
                secret_name: "APP_CREDENTIAL".into(),
                networking: Networking::Unrestricted,
            }
        },
        |row| {
            row.descriptor.public.auth = CredentialAuth::EnvironmentVariable {
                secret_name: "APP_CREDENTIAL".into(),
                networking: Networking::Limited {
                    allowed_hosts: vec!["other.test".into()],
                },
            }
        },
        |row| row.sealed.version += 1,
        |row| row.sealed.nonce.truncate(NONCE_BYTES - 1),
        |row| row.sealed.ciphertext.truncate(TAG_BYTES),
        |row| *row.sealed.ciphertext.last_mut().expect("认证标签") ^= 1,
    ];
    for mutate in mutations {
        let mut row = original.clone();
        mutate(&mut row);
        assert!(matches!(
            key.open_credential(&row),
            Err(VaultError::CredentialUnavailable)
        ));
    }
    let wrong_key = fresh_key();
    assert!(matches!(
        wrong_key.open_credential(&original),
        Err(VaultError::CredentialUnavailable)
    ));
    let mut rebound = original.clone();
    rebound.sealed.key_id = wrong_key.id().into();
    assert!(matches!(
        wrong_key.open_credential(&rebound),
        Err(VaultError::CredentialUnavailable)
    ));

    let mut another = descriptor();
    another.public.id = validation::issue_id("cred_");
    let mut another = key.seal_credential(another, &secret).expect("另一凭据");
    another.sealed = original.sealed;
    assert!(matches!(
        key.open_credential(&another),
        Err(VaultError::CredentialUnavailable)
    ));
}

#[test]
fn mount_aead_binds_every_identity_field_and_the_canonical_plan() {
    let key = fresh_key();
    let (mount, identity) = mount();
    let bytes = manifest();
    let sealed = key
        .seal_mount(mount, &identity, bytes.clone())
        .expect("密封挂载");
    assert!(*key.open_mount(&sealed, &identity).expect("打开有效挂载") == *bytes);

    let mutations: [fn(&mut MountIdentity); 3] = [
        |id| id.root_session_id.push('x'),
        |id| id.logical_env_id.push('x'),
        |id| id.sandbox_id.push('x'),
    ];
    for mutate in mutations {
        let mut wrong = identity.clone();
        mutate(&mut wrong);
        assert!(matches!(
            key.open_mount(&sealed, &wrong),
            Err(VaultError::SnapshotUnavailable)
        ));
    }
    let mutations: [fn(&mut Mount); 4] = [
        |m| m.logical_id.push('x'),
        |m| m.generation += 1,
        |m| m.vault_ids = vec![validation::issue_id("vault_")],
        |m| m.allowed_domains = None,
    ];
    for mutate in mutations {
        let mut wrong = sealed.clone();
        mutate(&mut wrong.mount);
        assert!(matches!(
            key.open_mount(&wrong, &identity),
            Err(VaultError::SnapshotUnavailable)
        ));
    }
    let credential = key
        .seal_credential(descriptor(), &secret_value())
        .expect("密封另一类型");
    let mut wrong = sealed;
    wrong.sealed = Some(credential.sealed);
    assert!(matches!(
        key.open_mount(&wrong, &identity),
        Err(VaultError::SnapshotUnavailable)
    ));
}

#[test]
fn aad_type_and_header_fields_are_authenticated_even_with_identical_payload() {
    let key = fresh_key();
    let aad = header(CREDENTIAL_DOMAIN, key.id()).expect("凭据域");
    let sealed = key
        .seal(&aad, &manifest(), MAX_SECRET_BYTES)
        .expect("密封测试输入");
    let wrong_domain = header(MOUNT_DOMAIN, key.id()).expect("挂载域");
    let mut wrong_version = aad.clone();
    wrong_version[4 + CREDENTIAL_DOMAIN.len() + 4 + 1] ^= 1;
    let wrong_key_id = header(CREDENTIAL_DOMAIN, PUBLIC_AAD_MARKER).expect("替换 AAD 标记");
    for wrong in [wrong_domain, wrong_version, wrong_key_id] {
        assert!(key.open(&sealed, &wrong, MAX_SECRET_BYTES).is_err());
    }
}

#[test]
fn random_failure_never_produces_an_envelope() {
    let key = fresh_key();
    let result = key.seal_with(b"public AAD", &manifest(), MAX_SECRET_BYTES, |_| {
        Err(CryptoError)
    });
    assert!(matches!(result, Err(CryptoError)));
}
