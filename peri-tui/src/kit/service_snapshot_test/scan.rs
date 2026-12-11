//! 工作区文件扫描。

/// C2 回归测试：scan_cwd_files_shallow 在临时目录正确收集文件相对路径。
#[test]
fn test_scan_cwd_files_shallow_collects_files() {
    let tmp = tempfile::tempdir().expect(
        "scan cwd files shallow collects files: isolated fixture workspace must remain accessible",
    );
    let root = tmp.path();

    // 顶层文件
    std::fs::write(root.join("a.txt"), "x").expect(
        "scan cwd files shallow collects files: isolated fixture workspace must remain accessible",
    );
    std::fs::write(root.join("b.rs"), "x").expect(
        "scan cwd files shallow collects files: isolated fixture workspace must remain accessible",
    );
    // 子目录文件（深度=2）
    std::fs::create_dir_all(root.join("src")).expect(
        "scan cwd files shallow collects files: isolated fixture workspace must remain accessible",
    );
    std::fs::write(root.join("src").join("mod.rs"), "x").expect(
        "scan cwd files shallow collects files: isolated fixture workspace must remain accessible",
    );
    // 忽略目录：node_modules 内文件不应出现
    std::fs::create_dir_all(root.join("node_modules").join("pkg")).expect(
        "scan cwd files shallow collects files: isolated fixture workspace must remain accessible",
    );
    std::fs::write(
        root.join("node_modules").join("pkg").join("ignored.js"),
        "x",
    )
    .expect(
        "scan cwd files shallow collects files: isolated fixture workspace must remain accessible",
    );

    let files = crate::kit::service_snapshot::file_scan::scan_cwd_files_shallow(root.to_str().expect("scan cwd files shallow collects files: fixture paths and protocol text must be valid UTF-8"));
    assert!(files.contains(&"a.txt".to_string()));
    assert!(files.contains(&"b.rs".to_string()));
    assert!(files.contains(&"src/mod.rs".to_string()));
    assert!(
        !files.iter().any(|f| f.contains("node_modules")),
        "ignored dir should be filtered out, got: {:?}",
        files
    );
}

/// C2 回归测试：不存在的目录返回空 Vec，不 panic。
#[test]
fn test_scan_cwd_files_shallow_nonexistent() {
    let files = crate::kit::service_snapshot::file_scan::scan_cwd_files_shallow(
        "/this/path/does/not/exist",
    );
    assert!(files.is_empty());
}

/// C2 回归测试：MAX_FILES 上限防止无限增长。
#[test]
fn test_scan_cwd_files_shallow_caps_at_max() {
    let tmp = tempfile::tempdir().expect(
        "scan cwd files shallow caps at max: isolated fixture workspace must remain accessible",
    );
    let root = tmp.path();
    // 创建 600 个文件（超过 MAX_FILES=500）
    for i in 0..600 {
        std::fs::write(root.join(format!("f{i}.txt")), "x").expect(
            "scan cwd files shallow caps at max: isolated fixture workspace must remain accessible",
        );
    }
    let files = crate::kit::service_snapshot::file_scan::scan_cwd_files_shallow(root.to_str().expect("scan cwd files shallow caps at max: fixture paths and protocol text must be valid UTF-8"));
    assert!(files.len() <= 500, "should cap at 500, got {}", files.len());
}
