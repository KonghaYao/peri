use std::path::Path;

use super::*;

#[test]
fn worker_argv_matches_the_bun_provider_shape() {
    let args = worker_args(Path::new("/tmp/ws"));
    let rendered: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        rendered,
        [
            "mcp-start",
            "peri",
            "--capability",
            "workspace",
            "--stdio",
            "--confine-to-workspace",
            "--workspace",
            "/tmp/ws",
        ]
    );
}

#[test]
fn worker_args_keep_non_utf8_workspace_paths() {
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let workspace = std::path::PathBuf::from(OsString::from_vec(b"/tmp/ws-\xff".to_vec()));
        let args = worker_args(&workspace);
        assert_eq!(args.len(), 8);
        assert_eq!(args[7], workspace.as_os_str());
    }
}
