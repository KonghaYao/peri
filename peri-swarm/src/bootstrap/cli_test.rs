use std::ffi::OsString;
use std::path::PathBuf;

use super::{parse, CheckConfigArgs, Command, ServeMode};
use crate::domain::LogicalId;

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

#[test]
fn a_bare_invocation_serves_the_compiled_default_mode() {
    let expected = if cfg!(feature = "rivet") {
        ServeMode::Cluster
    } else {
        ServeMode::Mini
    };
    assert_eq!(
        parse(args(&[])).expect("bare invocation"),
        Command::Serve { mode: expected }
    );
}

#[test]
fn mini_is_the_only_serve_flag_and_any_extra_argument_is_a_usage_error() {
    assert_eq!(
        parse(args(&["--mini"])).expect("--mini"),
        Command::Serve {
            mode: ServeMode::Mini
        }
    );
    assert_eq!(
        parse(args(&["--mini", "--probe"]))
            .expect_err("extra serve argument")
            .to_string(),
        "usage: peri-swarm [--mini]"
    );
    assert_eq!(
        parse(args(&["--serve"]))
            .expect_err("unknown command")
            .to_string(),
        "usage: peri-swarm [--mini]"
    );
}

#[test]
fn vault_commands_keep_their_existing_spellings_and_errors() {
    assert_eq!(
        parse(args(&["vault-rekey"])).expect("vault-rekey"),
        Command::VaultRekey
    );
    assert_eq!(
        parse(args(&["vault-rekey", "extra"]))
            .expect_err("vault-rekey takes no argument")
            .to_string(),
        "vault-rekey 不接受参数"
    );
    assert_eq!(
        parse(args(&["vault-drain"]))
            .expect_err("missing id")
            .to_string(),
        "用法：peri-swarm vault-drain <logical-id>"
    );
    assert_eq!(
        parse(args(&["vault-drain", "agent-01", "extra"]))
            .expect_err("extra id")
            .to_string(),
        "用法：peri-swarm vault-drain <logical-id>"
    );
    let id = LogicalId::parse("agent-01").expect("valid logical id");
    assert_eq!(
        parse(args(&["vault-drain", "agent-01"])).expect("vault-drain"),
        Command::VaultDrain(id)
    );
}

#[test]
fn check_config_flags_are_order_independent_and_default_to_the_build_mode() {
    let expected_mini = !cfg!(feature = "rivet");
    assert_eq!(
        parse(args(&["check-config"])).expect("check-config"),
        Command::CheckConfig(CheckConfigArgs {
            mini: expected_mini,
            probe: false,
            json: false,
            compare: None,
        })
    );
    assert_eq!(
        parse(args(&[
            "check-config",
            "--json",
            "--compare",
            "baseline.json",
            "--probe",
            "--cluster",
        ]))
        .expect("all check flags"),
        Command::CheckConfig(CheckConfigArgs {
            mini: false,
            probe: true,
            json: true,
            compare: Some(PathBuf::from("baseline.json")),
        })
    );
    assert_eq!(
        parse(args(&["check-config", "--mini"])).expect("mini check"),
        Command::CheckConfig(CheckConfigArgs {
            mini: true,
            probe: false,
            json: false,
            compare: None,
        })
    );
}

#[test]
fn contradictory_or_incomplete_check_config_flags_are_usage_errors() {
    let usage = "usage: peri-swarm check-config [--mini|--cluster] [--probe] [--json] [--compare <baseline.json>]";
    assert_eq!(
        parse(args(&["check-config", "--mini", "--cluster"]))
            .expect_err("two modes")
            .to_string(),
        usage
    );
    assert_eq!(
        parse(args(&["check-config", "--compare"]))
            .expect_err("missing baseline path")
            .to_string(),
        usage
    );
    assert_eq!(
        parse(args(&["check-config", "--baseline", "x"]))
            .expect_err("unknown flag")
            .to_string(),
        usage
    );
}
