use super::is_absolute_workspace;

#[test]
fn workspace_path_is_judged_in_the_sandbox_namespace() {
    // 真实桥（Linux 私有 UDS）只产生 POSIX 路径；宿主平台不改变该契约，
    // 所以判定不能落到宿主 `Path::is_absolute()` 上（Windows 会拒绝 `/workspace`）。
    // `//server/share` 以 POSIX 根开头也按 rooted 处理；它不在桥的产出契约内，
    // 这里不额外收紧，避免把命名空间判定与宿主 UNC 语义混在一起。
    for absolute in ["/workspace/env_vlt_x", "/workspace", "/"] {
        assert!(is_absolute_workspace(absolute), "{absolute}");
    }
    // 空串、相对路径与宿主原生前缀都不是沙箱命名空间路径。
    for relative in [
        "",
        "workspace/x",
        "./x",
        "../workspace",
        r"C:\workspace",
        r"\\server\share",
    ] {
        assert!(!is_absolute_workspace(relative), "{relative}");
    }
}
