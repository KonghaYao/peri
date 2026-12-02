use std::ffi::OsString;

use super::*;

fn argv(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

fn temp_workspace() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[test]
fn accepts_the_provider_argv_shape() {
    let directory = temp_workspace();
    let workspace = directory.path().to_str().unwrap();
    let parsed = parse_args(&argv(&[
        "peri",
        "--capability",
        "workspace",
        "--stdio",
        "--confine-to-workspace",
        "--workspace",
        workspace,
    ]))
    .unwrap();
    assert_eq!(parsed.workspace(), directory.path().canonicalize().unwrap());
}

#[test]
fn accepts_equals_forms_and_any_flag_order() {
    let directory = temp_workspace();
    let workspace = format!("--workspace={}", directory.path().display());
    let parsed = parse_args(&argv(&[
        "--stdio",
        "--capability=workspace",
        "--confine-to-workspace",
        "peri",
        workspace.as_str(),
    ]))
    .unwrap();
    assert_eq!(parsed.workspace(), directory.path().canonicalize().unwrap());
}

#[test]
fn requires_the_fixed_worker_shape() {
    let directory = temp_workspace();
    let workspace = directory.path().to_str().unwrap();
    let cases: [(&[&str], &str); 5] = [
        (
            &[
                "--capability",
                "workspace",
                "--stdio",
                "--confine-to-workspace",
                "--workspace",
                workspace,
            ],
            "requires the `peri` instance",
        ),
        (
            &[
                "peri",
                "--capability",
                "workspace",
                "--confine-to-workspace",
                "--workspace",
                workspace,
            ],
            "requires --stdio",
        ),
        (
            &[
                "peri",
                "--capability",
                "workspace",
                "--stdio",
                "--workspace",
                workspace,
            ],
            "requires --confine-to-workspace",
        ),
        (
            &[
                "peri",
                "--stdio",
                "--confine-to-workspace",
                "--workspace",
                workspace,
            ],
            "requires --capability",
        ),
        (
            &[
                "peri",
                "--capability",
                "workspace",
                "--stdio",
                "--confine-to-workspace",
            ],
            "requires --workspace",
        ),
    ];
    for (arguments, expected) in cases {
        let error = parse_args(&argv(arguments)).unwrap_err();
        assert!(
            error.message().contains(expected),
            "{}: {}",
            error.message(),
            expected
        );
    }
}

#[test]
fn refuses_other_capabilities_and_http_transports() {
    let directory = temp_workspace();
    let workspace = directory.path().to_str().unwrap();
    let error = parse_args(&argv(&[
        "peri",
        "--capability",
        "web",
        "--stdio",
        "--confine-to-workspace",
        "--workspace",
        workspace,
    ]))
    .unwrap_err();
    assert!(error.message().contains("only serve the `workspace`"));

    let error = parse_args(&argv(&[
        "peri",
        "--capability",
        "workspace,web",
        "--stdio",
        "--confine-to-workspace",
        "--workspace",
        workspace,
    ]))
    .unwrap_err();
    assert!(error.message().contains("only serve the `workspace`"));

    let error = parse_args(&argv(&[
        "peri",
        "--capability",
        "workspace",
        "--http",
        "--workspace",
        workspace,
    ]))
    .unwrap_err();
    assert!(error.message().contains("stdio only"));
}

#[test]
fn rejects_unknown_arguments_and_extra_positionals() {
    let directory = temp_workspace();
    let workspace = directory.path().to_str().unwrap();
    let error = parse_args(&argv(&[
        "peri",
        "--capability",
        "workspace",
        "--stdio",
        "--confine-to-workspace",
        "--workspace",
        workspace,
        "--srt-apply-seccomp",
    ]))
    .unwrap_err();
    assert!(error.message().contains("unknown argument"));

    let error = parse_args(&argv(&[
        "peri",
        "workspace",
        "--capability",
        "workspace",
        "--stdio",
        "--confine-to-workspace",
        "--workspace",
        workspace,
    ]))
    .unwrap_err();
    assert!(error.message().contains("unexpected positional"));
}

#[test]
fn workspace_must_exist_and_be_a_directory() {
    let directory = temp_workspace();
    let missing = directory.path().join("missing");
    let error = parse_args(&argv(&[
        "peri",
        "--capability",
        "workspace",
        "--stdio",
        "--confine-to-workspace",
        "--workspace",
        missing.to_str().unwrap(),
    ]))
    .unwrap_err();
    assert!(error.message().contains("cannot resolve workspace"));

    let file = directory.path().join("file");
    std::fs::write(&file, b"x").unwrap();
    let error = parse_args(&argv(&[
        "peri",
        "--capability",
        "workspace",
        "--stdio",
        "--confine-to-workspace",
        "--workspace",
        file.to_str().unwrap(),
    ]))
    .unwrap_err();
    assert!(error.message().contains("is not a directory"));
}
