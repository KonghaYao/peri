//! Explicit setup selection and trusted-host argument conflicts.

use clap::Parser;

use super::{Cli, Commands, validate_cli};

#[test]
fn cli_parses_setup_flag_for_default_and_acp_commands() {
    let top_level =
        Cli::try_parse_from(["peri", "--setup"]).expect("peri --setup: top-level setup must parse");
    assert!(top_level.setup);
    assert!(top_level.command.is_none());

    let acp = Cli::try_parse_from(["peri", "acp", "--setup"])
        .expect("peri acp --setup: global setup flag must parse after the subcommand");
    assert!(acp.setup);
    assert!(matches!(acp.command, Some(Commands::Acp { .. })));
}

#[test]
fn cli_defaults_setup_to_false() {
    let cli = Cli::try_parse_from(["peri"]).expect("peri: defaults must parse");
    assert!(!cli.setup);
}

#[test]
fn validate_cli_rejects_setup_with_settings_stdin() {
    let cli = Cli::try_parse_from(["peri", "acp", "--settings-stdin", "--setup"])
        .expect("the conflict must reach validate_cli, not clap");
    assert_eq!(
        validate_cli(&cli).expect_err("--setup with --settings-stdin must be rejected"),
        "--setup cannot be combined with --settings-stdin"
    );
}

#[test]
fn validate_cli_accepts_setup_without_settings_stdin() {
    let cli = Cli::try_parse_from(["peri", "acp", "--setup"])
        .expect("peri acp --setup: valid setup invocation");
    assert!(validate_cli(&cli).is_ok());
}

#[test]
fn settings_stdin_alone_enters_acp_without_setup() {
    let cli = Cli::try_parse_from(["peri", "acp", "--settings-stdin"])
        .expect("trusted launcher arguments");
    assert!(!cli.setup);
    assert!(validate_cli(&cli).is_ok());
}
