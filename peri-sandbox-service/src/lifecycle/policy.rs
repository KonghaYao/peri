//! Instance policy for the embedded SRT. Keep the managed state and executable
//! configuration outside the workspace's write scope.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::launch::SandboxLayout;
use super::provider::ProviderKind;
use super::worker::LaunchError;
use crate::settings::Profile;

pub(crate) const DEFAULT_READ_PATHS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/opt/homebrew",
    "/System",
    "/Library",
    "/private/etc",
    "/private/var/select",
    "/var/select",
    "/etc",
    "/Applications/Xcode.app",
];
pub(crate) const DEFAULT_DOMAINS: &[&str] = &[
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
    "raw.githubusercontent.com",
    "registry.npmjs.org",
    "registry.yarnpkg.com",
    "pypi.org",
    "files.pythonhosted.org",
    "crates.io",
    "static.crates.io",
    "index.crates.io",
    "proxy.golang.org",
    "sum.golang.org",
    "deno.land",
    "jsr.io",
    "repo1.maven.org",
    "repo.maven.apache.org",
    "api.anthropic.com",
    "api.openai.com",
];

pub(super) fn write(
    layout: &SandboxLayout,
    executable: &Path,
    provider: ProviderKind,
    profile: Option<&Profile>,
    edit: impl FnOnce(&mut serde_json::Value),
) -> Result<(), LaunchError> {
    let io_error = |error: std::io::Error| {
        LaunchError::start_failed(format!("cannot write {}: {error}", layout.policy.display()))
    };
    let managed = layout
        .sandbox_root
        .parent()
        .ok_or_else(|| LaunchError::start_failed("sandbox policy root has no parent"))?;
    let mut read = Vec::new();
    let paths: Vec<&Path> = match profile {
        Some(profile) => profile.runtime_read_paths.iter().map(Path::new).collect(),
        None => DEFAULT_READ_PATHS
            .iter()
            .map(Path::new)
            .filter(|path| path.exists())
            .collect(),
    };
    for candidate in paths.into_iter().chain(std::iter::once(executable)) {
        let canonical = candidate.canonicalize().map_err(|error| {
            LaunchError::start_failed(format!(
                "invalid SRT read path {}: {error}",
                candidate.display()
            ))
        })?;
        if [candidate, canonical.as_path()]
            .iter()
            .any(|path| path.starts_with(managed) || managed.starts_with(path))
        {
            return Err(LaunchError::start_failed(format!(
                "SRT read path overlaps managed state: {}",
                candidate.display()
            )));
        }
        read.extend([candidate.to_owned(), canonical]);
    }
    if provider == ProviderKind::MacosProcessGroup {
        if let Some(parent) = executable.parent().filter(|p| !managed.starts_with(p)) {
            read.push(parent.to_owned());
        }
    }
    if let Some(tool) = executable
        .parent()
        .map(|p| p.join("socat"))
        .filter(|p| p.is_file())
    {
        let canonical = tool.canonicalize().map_err(io_error)?;
        if canonical.starts_with(managed) {
            return Err(LaunchError::start_failed(
                "SRT host helper overlaps managed state",
            ));
        }
        read.extend([tool, canonical]);
    }
    read.extend(
        ["/dev/null", "/dev/zero", "/dev/urandom", "/dev/random"]
            .into_iter()
            .map(PathBuf::from)
            .filter(|path| path.exists()),
    );
    let tmp = if provider == ProviderKind::SystemdUserUnit {
        // The unit creates this path inside its own PrivateTmp.
        PathBuf::from("/tmp/claude")
    } else {
        layout.tmp.clone()
    };
    read.extend([layout.workspace.clone(), layout.home.clone(), tmp.clone()]);
    read.sort();
    read.dedup();
    let domains: Vec<&str> = match profile {
        Some(profile) => profile.allowed_domains.iter().map(String::as_str).collect(),
        None => DEFAULT_DOMAINS.to_vec(),
    };
    let mut policy = json!({
        "filesystem": {
            "denyRead": ["/"],
            "allowRead": read,
            "allowWrite": [&layout.workspace, &layout.home, &tmp],
            "denyWrite": [],
            "allowGitConfig": true
        },
        "network": {
            "allowedDomains": domains,
            "deniedDomains": [],
            "strictAllowlist": true,
            "allowAllUnixSockets": false
        }
    });
    edit(&mut policy);
    let mut temporary = tempfile::NamedTempFile::new_in(&layout.sandbox_root).map_err(io_error)?;
    temporary
        .write_all(policy.to_string().as_bytes())
        .map_err(io_error)?;
    temporary.as_file().sync_all().map_err(io_error)?;
    temporary
        .persist(&layout.policy)
        .map_err(|error| io_error(error.error))?;
    Ok(())
}
