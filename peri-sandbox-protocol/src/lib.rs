//! Shared Sandbox v1 identity and Vault wire metadata.

use sha2::{Digest, Sha256};

pub const WORKSPACE_HEADER: &str = "x-peri-sandbox-workspace";
const SANDBOX_ID_PREFIX: &str = "sbx_";
const SANDBOX_ID_SEED: &str = "peri-sandbox-session:";
const SANDBOX_ID_HEX_LEN: usize = 32;

/// Stable mapping shared by Swarm ordinary workspaces and the Vault runtime.
#[must_use]
pub fn derive_sandbox_id(logical_env_id: &str) -> String {
    let digest = Sha256::digest(format!("{SANDBOX_ID_SEED}{logical_env_id}").as_bytes());
    let mut id = String::with_capacity(SANDBOX_ID_PREFIX.len() + SANDBOX_ID_HEX_LEN);
    id.push_str(SANDBOX_ID_PREFIX);
    for byte in digest.iter().take(SANDBOX_ID_HEX_LEN / 2) {
        id.push(hex_digit(byte >> 4));
        id.push(hex_digit(byte & 0x0f));
    }
    id
}

fn hex_digit(value: u8) -> char {
    char::from(if value < 10 {
        b'0' + value
    } else {
        b'a' + (value - 10)
    })
}

#[must_use]
pub fn is_sandbox_id(value: &str) -> bool {
    value.strip_prefix(SANDBOX_ID_PREFIX).is_some_and(|hex| {
        hex.len() == SANDBOX_ID_HEX_LEN
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

pub const VAULT_VERSION: u8 = 1;
pub const VAULT_VERSION_HEADER: &str = "x-peri-vault-runtime";
pub const VAULT_SOCKET_ENV: &str = "PERI_SANDBOX_VAULT_SOCKET";
pub const VAULT_DEFAULT_SOCKET: &str = "/run/peri-vault/v.sock";
pub const VAULT_CONTROL_ORIGIN: &str = "http://peri-vault-control.invalid";
pub const SRT_VERSION: &str = "0.0.83";
pub const SRT_FINGERPRINT: &str = "036c6c61bcd3f12c792908c772258e7aa37dbba7:peri-masked-headers-v2";
pub const VAULT_MAX_BODY: usize = 512 * 1024;
pub const VAULT_MAX_CREDENTIALS: usize = 32;
pub const VAULT_MAX_SECRET_BYTES: usize = 8192;
pub const VAULT_MAX_HOSTS: usize = 16;
pub const VAULT_MAX_DOMAINS: usize = 32;

pub fn valid_secret_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    if value.len() > 128
        || !bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return false;
    }
    let upper = value.to_ascii_uppercase();
    let reserved_prefixes = [
        "CODEX_",
        "PERI_",
        "LD_",
        "DYLD_",
        "BASH_FUNC_",
        "SRT_",
        "NODE_",
        "BUN_",
    ];
    let reserved = [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "FTP_PROXY",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "CURL_CA_BUNDLE",
        "REQUESTS_CA_BUNDLE",
        "PIP_CERT",
        "GIT_SSL_CAINFO",
        "AWS_CA_BUNDLE",
        "CARGO_HTTP_CAINFO",
        "DENO_CERT",
        "CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE",
        "NIX_SSL_CERT_FILE",
        "PATH",
        "HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "PWD",
        "OLDPWD",
        "SHELL",
        "ENV",
        "BASH_ENV",
        "IFS",
        "SHELLOPTS",
        "BASHOPTS",
        "CDPATH",
        "ZDOTDIR",
        "PYTHONPATH",
        "PYTHONHOME",
        "RUBYOPT",
        "RUBYLIB",
        "PERL5OPT",
        "PERL5LIB",
        "JAVA_TOOL_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "_JAVA_OPTIONS",
        "GCONV_PATH",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "__PROTO__",
        "CONSTRUCTOR",
        "PROTOTYPE",
        "TOSTRING",
        "VALUEOF",
        "HASOWNPROPERTY",
    ];
    !reserved_prefixes
        .iter()
        .any(|prefix| upper.starts_with(prefix))
        && !reserved.contains(&upper.as_str())
}

pub fn valid_secret_value(value: &[u8]) -> bool {
    !value.is_empty()
        && value.len() <= VAULT_MAX_SECRET_BYTES
        && value.first() != Some(&b' ')
        && value.last() != Some(&b' ')
        && value.iter().all(|byte| (b' '..=b'~').contains(byte))
}

pub fn normalized_host(value: &str) -> Option<String> {
    if value.is_empty() || value.len() > 253 || !value.is_ascii() {
        return None;
    }
    let value = value.to_ascii_lowercase();
    let valid_labels = value.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if !valid_labels {
        return None;
    }
    match url::Host::parse(&value).ok()? {
        url::Host::Domain(host) if host == value => Some(value),
        url::Host::Ipv4(ip) if ip.to_string() == value => Some(value),
        _ => None,
    }
}
