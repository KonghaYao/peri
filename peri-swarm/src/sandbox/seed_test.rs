//! Seed receipt workspace checks. The Windows branch is compiled and run by the
//! Windows CI job; local macOS runs only exercise the Unix branch.

use super::valid_workspace;

const SANDBOX: &str = "sbx_0123456789abcdef0123456789abcdef";

#[cfg(unix)]
#[test]
fn workspace_requires_a_clean_absolute_posix_path() {
    assert!(valid_workspace(
        &format!("/root/{SANDBOX}/workspace"),
        SANDBOX
    ));
    assert!(valid_workspace(
        "/var/lib/peri-sandbox/sandboxes/sbx_other/workspace",
        "sbx_other"
    ));
    for path in [
        format!("relative/{SANDBOX}/workspace"),
        format!("/{SANDBOX}/workspace"),
        format!("/root/{SANDBOX}/workspace/nested"),
        format!("/root/{SANDBOX}/workspace/"),
        format!("/root/{SANDBOX}/../workspace"),
        format!("/root/../{SANDBOX}/workspace"),
        format!("/root/./{SANDBOX}/workspace"),
        format!("/root//{SANDBOX}/workspace"),
        format!("/root/{SANDBOX}/workspace\\nested"),
        format!("/root/{SANDBOX}/workspace\0"),
        "/root/sbx_wrong/workspace".to_owned(),
        String::new(),
        "/".to_owned(),
    ] {
        assert!(!valid_workspace(&path, SANDBOX), "{path:?}");
    }
}

#[cfg(windows)]
#[test]
fn workspace_accepts_native_drive_unc_and_verbatim_paths() {
    for path in [
        format!(r"C:\root\{SANDBOX}\workspace"),
        format!(r"C:/root/{SANDBOX}/workspace"),
        format!(r"\\?\C:\root\{SANDBOX}\workspace"),
        format!(r"\\server\share\root\{SANDBOX}\workspace"),
        format!(r"\\?\UNC\server\share\root\{SANDBOX}\workspace"),
    ] {
        assert!(valid_workspace(&path, SANDBOX), "{path}");
    }
    assert!(valid_workspace(
        r"D:\sandboxes\sbx_other\workspace",
        "sbx_other"
    ));
}

#[cfg(windows)]
#[test]
fn workspace_rejects_relative_traversal_and_shallow_roots() {
    for path in [
        format!(r"root\{SANDBOX}\workspace"),
        format!(r"C:root\{SANDBOX}\workspace"),
        format!(r"\root\{SANDBOX}\workspace"),
        // A verbatim prefix disables `/` as a separator, so this is not a valid
        // absolute path even though it starts like one.
        format!(r"\\?\C:/root/{SANDBOX}/workspace"),
        format!("/root/{SANDBOX}/workspace"),
        format!(r"C:\root\..\{SANDBOX}\workspace"),
        format!(r"C:\root\{SANDBOX}\.\workspace"),
        format!("C:\\root\\{SANDBOX}\\workspace\\"),
        format!(r"C:\root\{SANDBOX}\\workspace"),
        format!(r"C:\{SANDBOX}\workspace"),
        format!(r"\\?\C:\{SANDBOX}\workspace"),
        format!(r"\\server\share\{SANDBOX}\workspace"),
        format!(r"C:\root\sbx_wrong\workspace"),
        format!("C:\\root\\{SANDBOX}\\workspace\0"),
        format!(r"C:\root\{SANDBOX}\workspacex"),
    ] {
        assert!(!valid_workspace(&path, SANDBOX), "{path:?}");
    }
}
