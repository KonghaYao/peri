//! Tests for update module.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[test]
fn script_url_without_proxy_uses_github_raw() {
    assert_eq!(
        super::script_url(false, false),
        "https://raw.githubusercontent.com/konghayao/peri/main/scripts/install.sh"
    );
    assert_eq!(
        super::script_url(false, true),
        "https://raw.githubusercontent.com/konghayao/peri/main/scripts/install.ps1"
    );
}

/// Mirrors the README "Get started" proxy example for mainland China.
#[test]
fn script_url_with_proxy_matches_readme_example() {
    assert_eq!(
        super::script_url(true, false),
        "https://github-proxy-5ad00a.netlify.app/konghayao/peri/raw/main/scripts/install.sh"
    );
    assert_eq!(
        super::script_url(true, true),
        "https://github-proxy-5ad00a.netlify.app/konghayao/peri/raw/main/scripts/install.ps1"
    );
}

#[test]
fn installer_env_matches_readme_example() {
    let env = super::installer_env(true);
    assert_eq!(
        env.vars,
        &[
            ("GITHUB_PROXY", "https://github-proxy-5ad00a.netlify.app"),
            (
                "GITHUB_API_PROXY",
                "https://github-proxy-5ad00a.netlify.app/api"
            ),
        ]
    );
    assert!(env.drop_github_token, "代理镜像不得收到 GITHUB_TOKEN");
}

#[test]
fn installer_env_keeps_direct_install_untouched() {
    let env = super::installer_env(false);
    assert!(env.vars.is_empty());
    assert!(!env.drop_github_token);
}

/// `PERI_INSTALL_DIR` 优先于 `~/.peri`，与 install.sh / install.ps1 一致。
#[test]
fn version_file_path_prefers_install_dir() {
    assert_eq!(
        super::version_file_path(
            Some(OsStr::new("/opt/peri")),
            Some(Path::new("/home/tester"))
        ),
        PathBuf::from("/opt/peri").join("current-version.txt")
    );
}

/// 未设置或空字符串都回退 `~/.peri/current-version.txt`；home 由调用方注入。
#[test]
fn version_file_path_falls_back_to_home_when_install_dir_is_unset_or_empty() {
    let home = Some(Path::new("/home/tester"));
    let expected = PathBuf::from("/home/tester")
        .join(".peri")
        .join("current-version.txt");

    assert_eq!(super::version_file_path(None, home), expected);
    assert_eq!(
        super::version_file_path(Some(OsStr::new("")), home),
        expected
    );
}

/// 没有 home 时保留旧行为：相对当前目录解析。
#[test]
fn version_file_path_without_home_resolves_relative_to_cwd() {
    assert_eq!(
        super::version_file_path(None, None),
        PathBuf::from(".").join(".peri").join("current-version.txt")
    );
}

/// 自定义安装目录下更新结束后回读到脚本写入的版本。
#[test]
fn installed_version_reads_from_install_dir_override() {
    let install_dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        install_dir.path().join("current-version.txt"),
        "agent-v1.17\n",
    )
    .unwrap();

    let version_file =
        super::version_file_path(Some(install_dir.path().as_os_str()), Some(home.path()));

    assert_eq!(super::read_version_file(&version_file), "agent-v1.17");
}

/// 未设置或空字符串时回读到 `~/.peri/current-version.txt`。
#[test]
fn installed_version_reads_from_home_fallback() {
    let home = tempfile::tempdir().unwrap();
    let peri_dir = home.path().join(".peri");
    std::fs::create_dir(&peri_dir).unwrap();
    std::fs::write(peri_dir.join("current-version.txt"), "agent-v1.17\n").unwrap();

    for install_dir in [None, Some(OsStr::new(""))] {
        let version_file = super::version_file_path(install_dir, Some(home.path()));
        assert_eq!(super::read_version_file(&version_file), "agent-v1.17");
    }
}

/// 版本文件缺失（或不可读）时仍返回 `unknown`，不因回读失败让更新报错。
#[test]
fn installed_version_reports_unknown_when_file_is_missing() {
    let install_dir = tempfile::tempdir().unwrap();

    let version_file = super::version_file_path(Some(install_dir.path().as_os_str()), None);

    assert_eq!(super::read_version_file(&version_file), "unknown");
}
