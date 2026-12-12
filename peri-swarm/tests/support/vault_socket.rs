use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use tempfile::TempDir;
use tokio::net::UnixListener;

// Keep the canonical path below Darwin's sockaddr_un limit. A long TMPDIR
// can use /tmp or a short private directory in the checkout. Neither
// fallback uses a symlink or changes the process-wide working directory.
pub fn private_socket() -> (TempDir, PathBuf, UnixListener) {
    for base in [PathBuf::from("/tmp"), std::env::temp_dir(), PathBuf::from(".")] {
        let Ok(dir) = tempfile::Builder::new()
            .prefix("pv-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(base)
        else {
            continue;
        };
        let parent = dir.path().canonicalize().expect("private directory");
        let path = parent.join("v.sock");
        if path.as_os_str().as_encoded_bytes().len() < 100 {
            let listener = UnixListener::bind(&path).expect("bind Vault socket");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .expect("restrict Vault socket");
            return (dir, path, listener);
        }
    }
    panic!("a writable short TMPDIR is required for Unix socket tests");
}
