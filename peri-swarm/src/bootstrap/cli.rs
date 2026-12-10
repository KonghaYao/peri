//! Command-line surface of the `peri-swarm` process.
//!
//! Parsing is pure: it reads arguments only, never the environment and never a
//! file. Every side effect (configuration, stores, telemetry) stays in `main`
//! and the `bootstrap` runner, so a typo fails before any resource is opened.
//!
//! The serve and Vault maintenance spellings are unchanged. `check-config` is a
//! read-only preflight: its flags select a mode and whether to probe, print JSON
//! or compare against a baseline report.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use crate::domain::LogicalId;

const SERVE_USAGE: &str = "usage: peri-swarm [--mini]";
const CHECK_USAGE: &str =
    "usage: peri-swarm check-config [--mini|--cluster] [--probe] [--json] [--compare <baseline.json>]";

/// Which entry the process serves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServeMode {
    Mini,
    Cluster,
}

impl ServeMode {
    #[must_use]
    pub const fn is_mini(self) -> bool {
        matches!(self, Self::Mini)
    }
}

/// `check-config` flags. `mini` is the resolved mode, not the raw flag: the
/// default follows the compiled entry ([`ServeMode`] default).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckConfigArgs {
    pub mini: bool,
    pub probe: bool,
    pub json: bool,
    pub compare: Option<PathBuf>,
}

/// One parsed command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    Serve { mode: ServeMode },
    CheckConfig(CheckConfigArgs),
    VaultRekey,
    VaultDrain(LogicalId),
}

/// A usage error. The text is shown verbatim on stderr.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CliError(String);

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

/// The mode a bare `peri-swarm` starts: Cluster when the `rivet` feature is
/// compiled, Mini otherwise (P5 §2.2).
#[must_use]
pub const fn default_serve_mode() -> ServeMode {
    if cfg!(feature = "rivet") {
        ServeMode::Cluster
    } else {
        ServeMode::Mini
    }
}

/// Parse process arguments without touching the environment.
pub fn parse<I>(args: I) -> Result<Command, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Ok(Command::Serve {
            mode: default_serve_mode(),
        });
    };
    match first.to_str() {
        Some("--mini") => {
            if args.next().is_some() {
                return Err(CliError(SERVE_USAGE.to_owned()));
            }
            Ok(Command::Serve {
                mode: ServeMode::Mini,
            })
        }
        Some("vault-rekey") => {
            if args.next().is_some() {
                return Err(CliError("vault-rekey 不接受参数".to_owned()));
            }
            Ok(Command::VaultRekey)
        }
        Some("vault-drain") => {
            let Some(id) = args.next() else {
                return Err(CliError(
                    "用法：peri-swarm vault-drain <logical-id>".to_owned(),
                ));
            };
            if args.next().is_some() {
                return Err(CliError(
                    "用法：peri-swarm vault-drain <logical-id>".to_owned(),
                ));
            }
            let id = id
                .into_string()
                .map_err(|_| CliError("用法：peri-swarm vault-drain <logical-id>".to_owned()))?;
            LogicalId::parse(&id)
                .map(Command::VaultDrain)
                .map_err(|error| CliError(error.to_string()))
        }
        Some("check-config") => parse_check_config(args.collect()),
        _ => Err(CliError(SERVE_USAGE.to_owned())),
    }
}

fn parse_check_config(rest: Vec<OsString>) -> Result<Command, CliError> {
    let mut mode: Option<bool> = None;
    let mut probe = false;
    let mut json = false;
    let mut compare = None;
    let mut args = rest.into_iter();
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("--mini") => set_mode(&mut mode, true)?,
            Some("--cluster") => set_mode(&mut mode, false)?,
            Some("--probe") => probe = true,
            Some("--json") => json = true,
            Some("--compare") => {
                let Some(path) = args.next() else {
                    return Err(CliError(CHECK_USAGE.to_owned()));
                };
                compare = Some(PathBuf::from(path));
            }
            _ => return Err(CliError(CHECK_USAGE.to_owned())),
        }
    }
    Ok(Command::CheckConfig(CheckConfigArgs {
        mini: mode.unwrap_or(!cfg!(feature = "rivet")),
        probe,
        json,
        compare,
    }))
}

fn set_mode(mode: &mut Option<bool>, mini: bool) -> Result<(), CliError> {
    match mode {
        Some(existing) if *existing != mini => Err(CliError(CHECK_USAGE.to_owned())),
        _ => {
            *mode = Some(mini);
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "cli_test.rs"]
mod tests;
