//! CLI parsing and file settings for a local instance. The SDK sends the same
//! options as an interactive caller, with no independent profile resolution.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use peri_sandbox_protocol::{derive_sandbox_id, is_sandbox_id};
use serde_json::{json, Value};
use uuid::Uuid;

use super::{invalid, Result};
use crate::config::{home_dir, is_normalized_absolute, SETTINGS_ENV};
use crate::lifecycle::{policy, SystemdLimits};
use crate::settings::{self, Settings};

#[derive(Default)]
pub(super) struct Options(BTreeMap<String, String>);

impl Options {
    pub(super) fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Self> {
        let mut args = args.into_iter();
        let mut options = Self::default();
        while let Some(flag) = args.next() {
            let flag = flag
                .into_string()
                .map_err(|_| invalid("expected a UTF-8 flag"))?;
            if !flag.starts_with("--") {
                return Err(invalid("expected a named option"));
            }
            let value = match flag.as_str() {
                "--stdio" | "--disabled-srt" | "--local" => String::new(),
                _ => args
                    .next()
                    .and_then(|v| v.into_string().ok())
                    .filter(|v| !v.is_empty() && !v.starts_with("--"))
                    .ok_or_else(|| invalid(format!("missing value for {flag}")))?,
            };
            if options.0.insert(flag, value).is_some() {
                return Err(invalid("duplicate option"));
            }
        }
        Ok(options)
    }

    pub(super) fn take(&mut self, key: &str) -> Option<String> {
        self.0.remove(key)
    }

    pub(super) fn finish(&self) -> Result<()> {
        if let Some(key) = self.0.keys().next() {
            return Err(invalid(format!("unexpected option: {key}")));
        }
        Ok(())
    }

    pub(super) fn number<T: FromStr>(&mut self, key: &str) -> Result<Option<T>> {
        self.take(key)
            .map(|value| value.parse().map_err(|_| invalid(format!("invalid {key}"))))
            .transpose()
    }

    pub(super) fn positive(&mut self, key: &str) -> Result<Option<u64>> {
        match self.number(key)? {
            Some(0) => Err(invalid(format!("{key} must be positive"))),
            other => Ok(other),
        }
    }

    pub(super) fn id(&mut self, generate: bool) -> Result<String> {
        match (self.take("--sandbox-id"), self.take("--session-key")) {
            (Some(id), None) if is_sandbox_id(&id) => Ok(id),
            (None, Some(key)) if !key.trim().is_empty() && key.len() <= 1024 => {
                Ok(derive_sandbox_id(&key))
            }
            (None, None) if generate => Ok(format!("sbx_{}", Uuid::new_v4().simple())),
            _ => Err(invalid("expected one valid --sandbox-id or --session-key")),
        }
    }

    pub(super) fn settings_path(&mut self) -> Result<(PathBuf, bool)> {
        let value = self
            .take("--settings")
            .or_else(|| std::env::var(SETTINGS_ENV).ok().filter(|s| !s.is_empty()));
        let path = settings::resolve_settings_path(value.as_deref(), home_dir().as_deref())?;
        Ok((path, value.is_some()))
    }

    pub(super) fn settings(&mut self) -> Result<Settings> {
        let (path, explicit) = self.settings_path()?;
        let mut settings = match settings::load(&path, explicit)?.settings {
            Some(settings) => settings,
            None => settings::parse_settings(&defaults(self.root(None)?)?).map_err(invalid)?,
        };
        settings.sandboxes_root = self.root(Some(&settings.sandboxes_root))?;
        Ok(settings)
    }

    pub(super) fn root(&mut self, fallback: Option<&Path>) -> Result<PathBuf> {
        match self.take("--sandboxes-root") {
            Some(root) if is_normalized_absolute(&root) => Ok(PathBuf::from(root)),
            Some(_) => Err(invalid("--sandboxes-root must be an absolute path")),
            None => fallback
                .map(Path::to_owned)
                .or_else(|| home_dir().map(|p| p.join(".peri-sandbox/sandboxes")))
                .ok_or_else(|| invalid("cannot resolve default sandboxes root")),
        }
    }

    pub(super) fn profile(&mut self, settings: &mut Settings) -> Result<()> {
        match (self.take("--profile"), self.take("--profile-json")) {
            (Some(name), None) if settings.profiles.contains_key(&name) => {
                settings.default_profile = Some(name);
            }
            (Some(_), None) => return Err(invalid("unknown profile")),
            (None, Some(raw)) => {
                let value =
                    serde_json::from_str(&raw).map_err(|_| invalid("invalid profile JSON"))?;
                let profile = settings::parse_profile(&value).map_err(invalid)?;
                settings.profiles.insert("inline".into(), profile);
                settings.default_profile = Some("inline".into());
            }
            (Some(_), Some(_)) => return Err(invalid("choose --profile or --profile-json")),
            (None, None) if settings.default_profile.is_none() && settings.profiles.len() > 1 => {
                return Err(invalid(
                    "multiple profiles require defaultProfile, --profile or --profile-json",
                ));
            }
            _ => {}
        }
        settings.startup_timeout_ms = self
            .positive("--startup-timeout-ms")?
            .or(settings.startup_timeout_ms);
        settings.stop_timeout_ms = self
            .positive("--stop-timeout-ms")?
            .or(settings.stop_timeout_ms);
        Ok(())
    }
}

pub(super) fn defaults(root: PathBuf) -> Result<Value> {
    let limits = SystemdLimits::default();
    let paths: Vec<_> = policy::DEFAULT_READ_PATHS
        .iter()
        .filter(|p| Path::new(p).exists())
        .collect();
    Ok(json!({
        "sandboxesRoot": root.to_str().ok_or_else(|| invalid("expected UTF-8 root"))?,
        "defaultProfile": "workspace-default",
        "profiles": {"workspace-default": {
            "allowedDomains": policy::DEFAULT_DOMAINS,
            "runtimeReadPaths": paths,
            "memoryMax": limits.memory_max, "tasksMax": limits.tasks_max, "cpuQuota": limits.cpu_quota
        }}
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Options {
        Options::parse(values.iter().map(OsString::from)).unwrap()
    }

    #[test]
    fn id_is_stable_but_delete_never_generates_one() {
        let mut options = args(&["--session-key", "test"]);
        assert_eq!(options.id(false).unwrap(), derive_sandbox_id("test"));
        assert!(options.id(false).is_err());
        assert!(is_sandbox_id(&options.id(true).unwrap()));
        assert!(args(&["--sandbox-id", "../other"]).id(false).is_err());
        assert!(args(&[
            "--session-key",
            "test",
            "--sandbox-id",
            &derive_sandbox_id("test")
        ])
        .id(true)
        .is_err());
    }

    #[test]
    fn ambiguous_settings_require_an_explicit_choice() {
        let mut settings =
            settings::parse_settings(&defaults("/tmp/example".into()).unwrap()).unwrap();
        settings.default_profile = None;
        let other = settings.profiles["workspace-default"].clone();
        settings.profiles.insert("another".into(), other);
        assert!(args(&[]).profile(&mut settings).is_err());
        args(&["--profile", "workspace-default"])
            .profile(&mut settings)
            .unwrap();
        assert_eq!(
            settings.default_profile.as_deref(),
            Some("workspace-default")
        );
    }

    #[test]
    fn named_and_inline_profiles_use_the_native_settings_schema() {
        let mut settings =
            settings::parse_settings(&defaults("/tmp/example".into()).unwrap()).unwrap();
        assert!(args(&["--profile", "absent"])
            .profile(&mut settings)
            .is_err());
        let profile = r#"{"memoryMax":"2G","tasksMax":12,"cpuQuota":"50%","runtimeReadPaths":[]}"#;
        assert!(
            args(&["--profile", "workspace-default", "--profile-json", profile])
                .profile(&mut settings)
                .is_err()
        );
        args(&["--profile-json", profile, "--stop-timeout-ms", "4000"])
            .profile(&mut settings)
            .unwrap();
        assert_eq!(
            settings.profiles[settings.default_profile.as_ref().unwrap()].tasks_max,
            12
        );
        assert_eq!(settings.stop_timeout_ms, Some(4000));
        assert!(args(&["--profile-json", r#"{"unknown":1}"#])
            .profile(&mut settings)
            .is_err());
    }
}
