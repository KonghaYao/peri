//! Metadata-only deployment and Vault execution policy.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::path::Path;

use peri_sandbox_protocol::{
    normalized_host, valid_secret_name, VAULT_MAX_CREDENTIALS, VAULT_MAX_DOMAINS, VAULT_MAX_HOSTS,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::settings::Profile;

use super::Error;

const PORTS: [&str; 2] = ["443", "8443"];
const MAX_COMPILED_HOSTS: usize = VAULT_MAX_CREDENTIALS * VAULT_MAX_HOSTS;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RequestPlan {
    allowed_domains: Option<Vec<String>>,
    credentials: Vec<RequestCredential>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RequestCredential {
    name: String,
    networking: Networking,
    #[serde(default)]
    allowed_hosts: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Networking {
    Limited,
    Unrestricted,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Plan {
    pub(crate) hosts: Vec<String>,
    pub(crate) allowed_domains: Vec<String>,
    pub(crate) credentials: Vec<Credential>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Credential {
    pub(crate) name: String,
    inject_hosts: Vec<String>,
}

#[derive(Default)]
pub(super) struct Deployment {
    domains: Vec<String>,
    credential_hosts: BTreeSet<String>,
}

impl Deployment {
    pub(super) fn from_profile(profile: Option<&Profile>) -> Self {
        match profile {
            Some(profile) => Self {
                domains: profile
                    .allowed_domains
                    .iter()
                    .map(|d| d.to_ascii_lowercase())
                    .collect(),
                credential_hosts: profile
                    .vault_credential_hosts
                    .iter()
                    .map(|d| d.to_ascii_lowercase())
                    .collect(),
            },
            None => Self::default(),
        }
    }

    fn covers(&self, host: &str, port: &str) -> bool {
        // The runtime resolves names once and applies the denied address policy
        // before connecting. Literal IP exceptions must be explicitly approved.
        if host == "localhost"
            || host.ends_with(".localhost")
            || (host.parse::<Ipv4Addr>().is_ok() && !self.credential_hosts.contains(host))
        {
            return false;
        }
        self.domains.iter().any(|pattern| {
            let rule = match pattern.rsplit_once(':') {
                Some((host, allowed_port)) if allowed_port == port => host,
                Some(_) => return false,
                None => pattern,
            };
            rule == host
                || rule
                    .strip_prefix('*')
                    .is_some_and(|suffix| suffix.starts_with('.') && host.ends_with(suffix))
        })
    }

    pub(super) fn compile(&self, request: RequestPlan) -> Result<Plan, Error> {
        if request.credentials.len() > VAULT_MAX_CREDENTIALS {
            return Err(Error::invalid());
        }
        let explicit = request
            .allowed_domains
            .map(|hosts| normalize(hosts, VAULT_MAX_DOMAINS))
            .transpose()?;
        let mut implied = BTreeSet::new();
        let mut credentials = Vec::with_capacity(request.credentials.len());
        for credential in request.credentials {
            let declared = normalize(credential.allowed_hosts, VAULT_MAX_HOSTS)?;
            let inject_hosts = match credential.networking {
                Networking::Limited if !declared.is_empty() => {
                    implied.extend(declared.iter().cloned());
                    declared
                }
                Networking::Unrestricted if declared.is_empty() => explicit
                    .clone()
                    .filter(|hosts| !hosts.is_empty())
                    .ok_or_else(Error::invalid)?,
                _ => return Err(Error::invalid()),
            };
            credentials.push(Credential {
                name: credential.name,
                inject_hosts,
            });
        }
        let hosts = explicit.unwrap_or_else(|| implied.into_iter().collect());
        let allowed_domains = hosts
            .iter()
            .flat_map(|host| {
                PORTS
                    .into_iter()
                    .filter(|port| self.covers(host, port))
                    .map(move |port| format!("{host}:{port}"))
            })
            .collect();
        let plan = Plan {
            hosts,
            allowed_domains,
            credentials,
        };
        self.check(&plan)?;
        Ok(plan)
    }

    pub(super) fn check(&self, plan: &Plan) -> Result<(), Error> {
        if plan.hosts.len() > MAX_COMPILED_HOSTS
            || plan.allowed_domains.len() > MAX_COMPILED_HOSTS * PORTS.len()
            || plan.credentials.len() > VAULT_MAX_CREDENTIALS
        {
            return Err(Error::invalid());
        }
        let declared: BTreeSet<_> = plan.hosts.iter().map(String::as_str).collect();
        let mut connected = BTreeSet::new();
        let mut endpoints = BTreeSet::new();
        for endpoint in &plan.allowed_domains {
            let (host, port) = endpoint.rsplit_once(':').ok_or_else(Error::invalid)?;
            if !PORTS.contains(&port)
                || normalized_host(host).as_deref() != Some(host)
                || !self.covers(host, port)
                || !endpoints.insert(endpoint)
            {
                return Err(Error::invalid());
            }
            connected.insert(host);
        }
        if declared.len() != plan.hosts.len() || declared != connected {
            return Err(Error::invalid());
        }
        let mut names = BTreeSet::new();
        for credential in &plan.credentials {
            let hosts: BTreeSet<_> = credential.inject_hosts.iter().map(String::as_str).collect();
            if !valid_secret_name(&credential.name)
                || !names.insert(&credential.name)
                || hosts.is_empty()
                || hosts.len() != credential.inject_hosts.len()
                || hosts.len() > VAULT_MAX_DOMAINS
                || hosts
                    .iter()
                    .any(|host| !connected.contains(host) || !self.credential_hosts.contains(*host))
            {
                return Err(Error::invalid());
            }
        }
        Ok(())
    }
}

fn normalize(values: Vec<String>, max: usize) -> Result<Vec<String>, Error> {
    if values.len() > max {
        return Err(Error::invalid());
    }
    let mut seen = BTreeSet::new();
    values
        .into_iter()
        .map(|host| {
            let host = normalized_host(&host).ok_or_else(Error::invalid)?;
            if !seen.insert(host.clone()) {
                return Err(Error::invalid());
            }
            Ok(host)
        })
        .collect()
}

pub(crate) fn entry_id(index: usize) -> String {
    format!("cred_{index}")
}

impl Plan {
    /// Set only non-secret declarations. The SRT supervisor reads values once
    /// from the inherited FD before starting the sandbox and any helpers.
    pub(crate) fn apply(&self, policy: &mut Value, source_fd: Option<i32>, ca: &Path) {
        let network = &mut policy["network"];
        network["allowedDomains"] = json!(self.allowed_domains);
        network["deniedResolvedAddresses"] = json!([
            "127.0.0.0/8",
            "::1",
            "169.254.0.0/16",
            "fe80::/10",
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "100.64.0.0/10",
            "fc00::/7",
            "fec0::/10",
        ]);
        policy["filesystem"]["denyRead"] = json!(["/", ca]);
        policy["filesystem"]["denyWrite"] = json!(["/sys/fs/cgroup"]);
        if let Some(fd) = source_fd {
            policy["network"]["tlsTerminate"] = json!({ "caKeyDir": ca });
            policy["network"]["refuseOpaqueTunnels"] = json!(true);
            policy["network"]["requireHostMatch"] = json!(true);
            // The Rust proxy rejects ambiguous targets whenever masked header
            // substitution is enabled. Its CLI rejects the old network key.
            let mut hosts: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            let mut entries = Vec::new();
            for (index, credential) in self.credentials.iter().enumerate() {
                let id = entry_id(index);
                for host in &credential.inject_hosts {
                    hosts.entry(host).or_default().push(id.clone());
                }
                entries.push(json!({
                    "id": id, "mode": "mask", "envVar": credential.name,
                    "sendAs": {"header":"Authorization"},
                }));
            }
            let hosts: BTreeMap<_, _> = hosts
                .into_iter()
                .map(|(host, ids)| (host, json!({"entries":ids,"responseGuard":"buffer-or-502"})))
                .collect();
            policy["credentials"] = json!({
                "source": {"fd":fd,"timeoutMs":5000,"substituteMaskedHeaders":true},
                "entries":entries,
                "hosts":hosts,
            });
        }
    }
}
