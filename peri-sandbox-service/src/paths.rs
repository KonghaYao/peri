//! 路径等价判断。
//!
//! Bun 的 `prepareSwarmRoot` 只校验真实目录与权限，不 `realpath` 绑定里存的根字符串
//! （`npm-packages/peri-sandbox/src/swarm/manager.ts`），所以 macOS 上
//! `PERI_SWARM_SANDBOXES_ROOT=/tmp/...` 写入的 `workspacePath` 是 `/tmp/...`；
//! 原生服务启动时把根目录 canonicalize 成 `/private/tmp/...`。迁移契约不要求读路径
//! 改写绑定（`describe` 在 reserve/start 前仍返回 Bun 存的字符串），因此比较前要把
//! 两侧都规范到同一真实位置。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// 对存在的最长前缀做 `canonicalize`，再拼回不存在的后缀。
///
/// 不创建任何目录。路径完全无法规范化时返回原值；调用方按「不等」处理，安全失败。
/// 只用于鉴权/一致性比较，**不**用于文件访问：文件桥的实际 I/O 仍从 root fd 逐级
/// `openat(O_NOFOLLOW)`。
#[must_use]
pub(crate) fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut missing: Vec<OsString> = Vec::new();
    let mut cursor = path.to_path_buf();
    loop {
        match std::fs::canonicalize(&cursor) {
            Ok(mut resolved) => {
                for component in missing.iter().rev() {
                    resolved.push(component);
                }
                return resolved;
            }
            Err(_) => {
                let Some(name) = cursor.file_name().map(std::ffi::OsStr::to_owned) else {
                    return path.to_path_buf();
                };
                missing.push(name);
                if !cursor.pop() {
                    return path.to_path_buf();
                }
            }
        }
    }
}

/// 两个路径是否指向同一位置（允许其中一侧尚不存在）。
#[must_use]
pub(crate) fn same_resolved_path(left: &Path, right: &Path) -> bool {
    canonicalize_existing_prefix(left) == canonicalize_existing_prefix(right)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_symlinked_prefix_resolves_to_the_same_location() {
        let directory = tempfile::tempdir().unwrap();
        let real = directory.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = directory.path().join("link");
        symlink(&real, &link).unwrap();
        let real_workspace = real.join("sbx_0123456789abcdef0123456789abcdef/workspace");
        let linked_workspace = link.join("sbx_0123456789abcdef0123456789abcdef/workspace");
        std::fs::create_dir_all(&real_workspace).unwrap();

        assert_eq!(
            canonicalize_existing_prefix(&linked_workspace),
            canonicalize_existing_prefix(&real_workspace)
        );
        assert!(same_resolved_path(&linked_workspace, &real_workspace));
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_suffix_is_compared_after_the_existing_prefix() {
        let directory = tempfile::tempdir().unwrap();
        let real = directory.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = directory.path().join("link");
        symlink(&real, &link).unwrap();

        assert!(same_resolved_path(
            &link.join("missing/workspace"),
            &real.join("missing/workspace")
        ));
        assert!(!same_resolved_path(
            &link.join("missing/workspace"),
            &real.join("other/workspace")
        ));
    }

    #[test]
    fn different_directories_do_not_match() {
        let directory = tempfile::tempdir().unwrap();
        let left = directory.path().join("left");
        let right = directory.path().join("right");
        std::fs::create_dir(&left).unwrap();
        std::fs::create_dir(&right).unwrap();
        assert!(!same_resolved_path(&left, &right));
    }
}
