use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use tempfile::TempDir;
use tokio::net::UnixListener;

// Check the canonical path against Darwin's sockaddr_un limit. A short /tmp
// still works when both TMPDIR and the checkout are deeply nested, while
// minimal environments may only have TMPDIR or a writable checkout.
pub fn private_socket() -> (TempDir, PathBuf, UnixListener) {
    for base in [
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
        PathBuf::from("."),
    ] {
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
