use std::path::Path;

use super::{
    key_digest, OpenDalTemplateObjectStore, TemplateObjectConfig, TemplateObjectError as Error,
    TemplateObjectStore,
};
use crate::domain::template_bundle::{
    bundle_sha256, InlineSeedFile, TemplateBundle, MAX_BUNDLE_BYTES,
};

fn bundle() -> Vec<u8> {
    TemplateBundle::new(vec![InlineSeedFile::new(
        "/workspace/a.bin".to_owned(),
        vec![0, 1, 255],
    )
    .unwrap()])
    .unwrap()
    .encode()
}

fn key_for(prefix: &str, bytes: &[u8]) -> String {
    format!(
        "{prefix}/tmpl_0190d4a0-0000-7000-8000-000000000001/{digest}.bundle",
        digest = bundle_sha256(bytes)
    )
}

#[test]
fn keys_require_a_safe_prefix_template_segment_and_lowercase_digest() {
    let prefix = "peri-swarm/templates/v1";
    let digest = "a".repeat(64);
    let good = format!("{prefix}/tmpl_fixture/{digest}.bundle");
    assert_eq!(key_digest(prefix, &good), Ok(digest.as_str()));
    for key in [
        format!("/{good}"),
        format!("{good}/"),
        format!("{prefix}/../{digest}.bundle"),
        format!("{prefix}/./{digest}.bundle"),
        format!("{prefix}//{digest}.bundle"),
        format!("{prefix}/a\\b/{digest}.bundle"),
        format!("{prefix}/a/b/{digest}.bundle"),
        format!("{prefix}/{digest}.bundle"),
        format!("{prefix}/tmpl_fixture/{digest}.txt"),
        format!("{prefix}/tmpl_fixture/{}.bundle", digest.to_uppercase()),
        format!("other/tmpl_fixture/{digest}.bundle"),
        format!("{prefix}/{}/{digest}.bundle", "b".repeat(512)),
    ] {
        assert_eq!(key_digest(prefix, &key), Err(Error::InvalidKey));
    }
    let at_limit = format!(
        "{prefix}/{}/{digest}.bundle",
        "b".repeat(512 - prefix.len() - 73)
    );
    assert_eq!(at_limit.len(), 512);
    assert!(key_digest(prefix, &at_limit).is_ok());
}

#[cfg(unix)]
mod fs {
    use std::fs;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;

    struct Fixture {
        _temp: TempDir,
        workspace: PathBuf,
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let workspace = base.join("workspace");
            fs::create_dir(&workspace).unwrap();
            Self {
                _temp: temp,
                workspace,
                root: base.join("template-objects"),
            }
        }

        fn config(&self) -> TemplateObjectConfig {
            TemplateObjectConfig::from_env_map(&self.workspace, |_| None).unwrap()
        }

        fn store(&self) -> OpenDalTemplateObjectStore {
            OpenDalTemplateObjectStore::open(&self.config()).unwrap()
        }

        fn write_invalid_object(&self, key: &str, bytes: &[u8]) {
            let target = self.root.join(key);
            fs::write(&target, bytes).unwrap();
            fs::set_permissions(target, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[tokio::test]
    async fn round_trip_is_private_and_idempotent() {
        let fixture = Fixture::new();
        let store = fixture.store();
        let bytes = bundle();
        let prefix = fixture.config().key_prefix().to_owned();
        let key = key_for(&prefix, &bytes);
        assert_eq!(store.get_bounded(&key).await, Err(Error::NotFound));
        store.delete(&key).await.unwrap();
        store.put_if_absent(&key, &bytes).await.unwrap();
        assert_eq!(store.get_bounded(&key).await.unwrap(), bytes);

        let target = fixture.root.join(&key);
        let original = fs::metadata(&target).unwrap();
        assert_eq!(original.mode() & 0o7777, 0o600);
        for dir in target
            .parent()
            .unwrap()
            .ancestors()
            .take_while(|p| p.starts_with(&fixture.root))
        {
            assert_eq!(fs::metadata(dir).unwrap().mode() & 0o7777, 0o700);
        }
        let tmp = fixture.root.join(".peri-tmp");
        assert_eq!(fs::metadata(&tmp).unwrap().mode() & 0o7777, 0o700);
        assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0);
        fixture.store().put_if_absent(&key, &bytes).await.unwrap();
        assert_eq!(original.ino(), fs::metadata(&target).unwrap().ino());

        store.delete(&key).await.unwrap();
        store.delete(&key).await.unwrap();
        assert_eq!(store.get_bounded(&key).await, Err(Error::NotFound));
    }

    #[tokio::test]
    async fn concurrent_operators_publish_the_same_object_once() {
        let fixture = Fixture::new();
        let a = fixture.store();
        let b = fixture.store();
        let bytes = bundle();
        let key = key_for(fixture.config().key_prefix(), &bytes);
        let (first, second) =
            tokio::join!(a.put_if_absent(&key, &bytes), b.put_if_absent(&key, &bytes));
        first.unwrap();
        second.unwrap();
        assert_eq!(b.get_bounded(&key).await.unwrap(), bytes);
        assert_eq!(
            fs::read_dir(fixture.root.join(".peri-tmp"))
                .unwrap()
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn rejects_oversize_corruption_and_truncation_without_overwriting() {
        let fixture = Fixture::new();
        let store = fixture.store();
        let bytes = bundle();
        let key = key_for(fixture.config().key_prefix(), &bytes);
        let target = fixture.root.join(&key);
        let oversize = vec![0; MAX_BUNDLE_BYTES + 1];
        assert_eq!(
            store.put_if_absent(&key, &oversize).await,
            Err(Error::TooLarge)
        );
        assert_eq!(
            store.put_if_absent(&key, &bytes[1..]).await,
            Err(Error::Corrupt)
        );
        assert_eq!(store.get_bounded(&key).await, Err(Error::NotFound));
        store.put_if_absent(&key, &bytes).await.unwrap();

        let mut bad = bytes.clone();
        *bad.last_mut().unwrap() ^= 1;
        for (existing, error) in [
            (&oversize[..], Error::TooLarge),
            (&bad[..], Error::Corrupt),
            (&bytes[..bytes.len() - 1], Error::Corrupt),
            (&[][..], Error::Corrupt),
        ] {
            fixture.write_invalid_object(&key, existing);
            assert_eq!(store.get_bounded(&key).await, Err(error));
            assert_eq!(store.put_if_absent(&key, &bytes).await, Err(Error::Corrupt));
            assert_eq!(fs::read(&target).unwrap(), existing);
        }
    }

    #[tokio::test]
    async fn refuses_symlinks_in_root_parent_or_object() {
        let fixture = Fixture::new();
        symlink(&fixture.workspace, &fixture.root).unwrap();
        assert!(OpenDalTemplateObjectStore::open(&fixture.config()).is_err());
        fs::remove_file(&fixture.root).unwrap();

        let store = fixture.store();
        let bytes = bundle();
        let prefix = fixture.config().key_prefix().to_owned();
        let key = key_for(&prefix, &bytes);
        store.put_if_absent(&key, &bytes).await.unwrap();
        let target = fixture.root.join(&key);
        store.delete(&key).await.unwrap();
        let outside = fixture.workspace.join("outside.bin");
        fs::write(&outside, &bytes).unwrap();
        symlink(&outside, &target).unwrap();
        assert_eq!(
            store.put_if_absent(&key, &bytes).await,
            Err(Error::Permission)
        );
        assert_eq!(store.get_bounded(&key).await, Err(Error::Permission));
        assert_eq!(store.delete(&key).await, Err(Error::Permission));
        fs::remove_file(&target).unwrap();
        let parent = target.parent().unwrap();
        fs::remove_dir(parent).unwrap();
        symlink(&fixture.workspace, parent).unwrap();
        assert_eq!(store.get_bounded(&key).await, Err(Error::Permission));
        assert_eq!(
            store.put_if_absent(&key, &bytes).await,
            Err(Error::Permission)
        );
        assert_eq!(store.delete(&key).await, Err(Error::Permission));
        assert_eq!(fs::read(outside).unwrap(), bytes);
    }

    #[tokio::test]
    async fn refuses_a_symlink_above_the_store_root_after_opening() {
        let fixture = Fixture::new();
        let parent = fixture.root.with_file_name("parent");
        let root = parent.join("objects");
        fs::create_dir(&parent).unwrap();
        let cfg = TemplateObjectConfig::from_env_map(&fixture.workspace, |name| {
            (name == "PERI_SWARM_TEMPLATE_OBJECT_ROOT").then(|| root.to_str().unwrap().to_owned())
        })
        .unwrap();
        let store = OpenDalTemplateObjectStore::open(&cfg).unwrap();
        let bytes = bundle();
        let key = key_for(cfg.key_prefix(), &bytes);
        store.put_if_absent(&key, &bytes).await.unwrap();

        let moved = parent.with_file_name("moved");
        fs::rename(&parent, &moved).unwrap();
        symlink(&moved, &parent).unwrap();
        assert_eq!(store.get_bounded(&key).await, Err(Error::Permission));
        assert_eq!(
            store.put_if_absent(&key, &bytes).await,
            Err(Error::Permission)
        );
        assert_eq!(store.delete(&key).await, Err(Error::Permission));
        assert_eq!(fs::read(moved.join("objects").join(&key)).unwrap(), bytes);
    }

    #[test]
    fn invalid_local_roots_fail_before_opening() {
        let fixture = Fixture::new();
        for root in [
            "relative",
            "/outside/../relative",
            "/",
            fixture.workspace.to_str().unwrap(),
        ] {
            assert!(
                TemplateObjectConfig::from_env_map(&fixture.workspace, |name| {
                    (name == "PERI_SWARM_TEMPLATE_OBJECT_ROOT").then(|| root.to_owned())
                })
                .is_err()
            );
        }
        assert!(TemplateObjectConfig::from_env_map(Path::new("/workspace"), |_| None).is_err());
        let nested = fixture.workspace.join("nested");
        assert!(
            TemplateObjectConfig::from_env_map(&fixture.workspace, |name| {
                (name == "PERI_SWARM_TEMPLATE_OBJECT_ROOT")
                    .then(|| nested.to_str().unwrap().to_owned())
            })
            .is_err()
        );
        let cfg = TemplateObjectConfig::from_env_map(&fixture.workspace, |name| {
            (name == "PERI_SWARM_TEMPLATE_BACKEND").then(String::new)
        })
        .unwrap();
        OpenDalTemplateObjectStore::open(&cfg).unwrap();
        assert!(fixture.root.is_dir());
    }
}

fn s3_config(
    overrides: &[(&str, &str)],
) -> Result<TemplateObjectConfig, crate::config::ConfigError> {
    TemplateObjectConfig::from_env_map(Path::new("/unneeded"), |name| {
        overrides
            .iter()
            .find_map(|(key, value)| (*key == name).then(|| (*value).to_owned()))
            .or_else(|| match name {
                "PERI_SWARM_TEMPLATE_BACKEND" => Some("s3".to_owned()),
                "PERI_SWARM_TEMPLATE_S3_BUCKET" => Some("template-object-fixtures".to_owned()),
                "PERI_SWARM_TEMPLATE_S3_REGION" => Some("us-east-1".to_owned()),
                _ => None,
            })
    })
}

fn s3_settings(config: &TemplateObjectConfig) -> &super::config::S3Config {
    match &config.backend {
        super::config::Backend::S3(settings) => settings,
        _ => panic!("expected an S3 configuration"),
    }
}

#[test]
fn s3_configuration_has_safe_defaults_and_fixed_errors() {
    let endpoint = "PERI_SWARM_TEMPLATE_S3_ENDPOINT";
    let region = "PERI_SWARM_TEMPLATE_S3_REGION";
    let prefix = "PERI_SWARM_TEMPLATE_S3_PREFIX";
    let allow_http = "PERI_SWARM_TEMPLATE_S3_ALLOW_HTTP";
    let virtual_hosted = "PERI_SWARM_TEMPLATE_S3_VIRTUAL_HOSTED_STYLE";
    let default = s3_config(&[]).unwrap();
    assert_eq!(default.key_prefix(), "peri-swarm/templates/v1");
    assert!(OpenDalTemplateObjectStore::open(&default).is_ok());
    assert!(!s3_settings(&default).allow_http);
    for (signing_region, suffix) in [
        ("eu-central-1", "amazonaws.com"),
        ("us-gov-west-1", "amazonaws.com"),
        ("cn-north-1", "amazonaws.com.cn"),
        ("eusc-de-east-1", "amazonaws.eu"),
        ("us-iso-east-1", "c2s.ic.gov"),
        ("us-isob-west-1", "sc2s.sgov.gov"),
        ("eu-isoe-west-1", "cloud.adc-e.uk"),
        ("us-isof-south-1", "csp.hci.ic.gov"),
    ] {
        let regional = s3_config(&[(region, signing_region)]).unwrap();
        assert_eq!(
            s3_settings(&regional).endpoint_url(),
            format!("https://s3.{signing_region}.{suffix}")
        );
    }
    let custom = s3_config(&[
        (region, "cn-north-1"),
        (endpoint, "https://custom-endpoint.invalid"),
        (prefix, "isolation/run"),
        (virtual_hosted, "1"),
    ])
    .unwrap();
    assert_eq!(custom.key_prefix(), "isolation/run");
    assert_eq!(
        s3_settings(&custom).endpoint_url(),
        "https://custom-endpoint.invalid/"
    );
    assert!(!format!("{custom:?}").contains("custom-endpoint.invalid"));

    let plaintext = s3_config(&[(endpoint, "http://127.0.0.1:9000"), (allow_http, "1")]).unwrap();
    assert!(s3_settings(&plaintext).allow_http);
    assert_eq!(
        s3_settings(&plaintext).endpoint_url(),
        "http://127.0.0.1:9000/"
    );
    assert!(
        OpenDalTemplateObjectStore::open(&plaintext).is_ok(),
        "an opted-in HTTP endpoint must build; OpenDAL passes the scheme to reqwest"
    );
    for (var, invalid) in [
        (endpoint, "minio.invalid:9000"),
        (endpoint, "http://127.0.0.1:9000"),
        (endpoint, "https:///minio.invalid"),
        (endpoint, "https://user:synthetic-marker@minio.invalid"),
        (endpoint, "https://minio.invalid/?v=synthetic-marker"),
        (prefix, "bad/../prefix"),
        (prefix, "bad//prefix"),
        (prefix, "/absolute"),
        (prefix, "trailing/"),
        (prefix, "Uppercase"),
        (prefix, &"a".repeat(129)),
        (allow_http, "yes"),
        (virtual_hosted, "2"),
        ("PERI_SWARM_TEMPLATE_S3_BUCKET", ""),
        ("PERI_SWARM_TEMPLATE_S3_REGION", ""),
        ("PERI_SWARM_TEMPLATE_BACKEND", "unexpected"),
    ] {
        let error = s3_config(&[(var, invalid)]).unwrap_err();
        assert!(error.to_string().contains(var));
        assert!(!format!("{error:?}").contains("synthetic-marker"));
    }
}

#[tokio::test]
async fn opening_s3_installs_a_working_http_transport() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route("/", axum::routing::get(|| async { "fixture" }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let config = s3_config(&[]).unwrap();
    OpenDalTemplateObjectStore::open(&config).unwrap();
    // 直接探测已安装的 transport，不加载 AWS 凭据，也不访问真实 S3。
    let request = axum::http::Request::get(format!("http://{address}/"))
        .body(opendal::Buffer::new())
        .unwrap();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        opendal::HttpTransporter::default().send(request),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(response.body().to_vec(), b"fixture");
    server.abort();
}

#[tokio::test]
#[ignore = "requires an isolated PERI_TEST_S3_BUCKET, PERI_TEST_S3_REGION and the standard AWS credential chain"]
async fn template_object_store_s3() {
    let config = TemplateObjectConfig::from_env_map(Path::new("/unneeded"), |name| {
        if name == "PERI_SWARM_TEMPLATE_BACKEND" {
            return Some("s3".to_owned());
        }
        name.strip_prefix("PERI_SWARM_TEMPLATE_S3_")
            .and_then(|suffix| std::env::var(format!("PERI_TEST_S3_{suffix}")).ok())
    })
    .unwrap();
    let store = OpenDalTemplateObjectStore::open(&config).unwrap();
    let bytes = bundle();
    let key = format!(
        "{}/tmpl_{}/{}.bundle",
        config.key_prefix(),
        uuid::Uuid::now_v7(),
        bundle_sha256(&bytes)
    );
    store.put_if_absent(&key, &bytes).await.unwrap();
    let same = store.put_if_absent(&key, &bytes).await;
    let fetched = store.get_bounded(&key).await;
    store.delete(&key).await.unwrap();
    store.delete(&key).await.unwrap();
    same.unwrap();
    assert_eq!(fetched.unwrap(), bytes);
    assert_eq!(store.get_bounded(&key).await, Err(Error::NotFound));
}
