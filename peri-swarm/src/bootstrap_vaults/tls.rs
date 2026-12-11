use std::{
    future::Future, io, net::SocketAddr, path::PathBuf, pin::Pin, sync::Arc, time::Duration,
};

use axum::{serve::Listener, Router};
use futures::{stream::FuturesUnordered, StreamExt};
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{server::TlsStream, TlsAcceptor};
use tokio_util::sync::CancellationToken;

use super::{BootstrapError, ConfigError};

const CERT_ENV: &str = "PERI_SWARM_VAULT_TLS_CERT_FILE";
const KEY_ENV: &str = "PERI_SWARM_VAULT_TLS_KEY_FILE";
const MAX_HANDSHAKES: usize = 64;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

type Connection = (TlsStream<TcpStream>, SocketAddr);
type Handshake = Pin<Box<dyn Future<Output = Option<Connection>> + Send>>;

pub(super) fn from_env() -> Result<TlsAcceptor, BootstrapError> {
    load(|name| std::env::var_os(name).map(PathBuf::from)).map_err(Into::into)
}

/// Read-only validation for `check-config`; never binds or accepts a
/// connection, but applies the same path/PEM rules as the serving entry.
pub(crate) fn validate(lookup: impl Fn(&str) -> Option<PathBuf>) -> Result<(), ConfigError> {
    load(lookup).map(|_| ())
}

fn load(lookup: impl Fn(&str) -> Option<PathBuf>) -> Result<TlsAcceptor, ConfigError> {
    let path = |variable| {
        lookup(variable)
            .filter(|p| p.is_absolute())
            .ok_or_else(|| ConfigError::Invalid {
                variable,
                reason: "Vault TLS requires an absolute PEM file path".into(),
            })
    };
    let invalid = |variable| ConfigError::Invalid {
        variable,
        reason: "Vault TLS material is unreadable or invalid".into(),
    };
    let certs = CertificateDer::pem_file_iter(path(CERT_ENV)?)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|_| invalid(CERT_ENV))?;
    let key = PrivateKeyDer::from_pem_file(path(KEY_ENV)?).map_err(|_| invalid(KEY_ENV))?;
    let mut tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| invalid(CERT_ENV))?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .map_err(|_| invalid(KEY_ENV))?;
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(tls)))
}

struct GatewayTls {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    pending: FuturesUnordered<Handshake>,
}

impl Listener for GatewayTls {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> Connection {
        loop {
            tokio::select! {
                Some(result) = self.pending.next(), if !self.pending.is_empty() => {
                    if let Some(connection) = result { return connection; }
                }
                (stream, addr) = Listener::accept(&mut self.tcp), if self.pending.len() < MAX_HANDSHAKES => {
                    let acceptor = self.acceptor.clone();
                    self.pending.push(Box::pin(async move {
                        let stream = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await.ok()?.ok()?;
                        Some((stream, addr))
                    }));
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.tcp.local_addr()
    }
}

pub(in crate::bootstrap) async fn serve_gateway(
    tcp: TcpListener,
    router: Router,
    tls: Option<TlsAcceptor>,
    shutdown: CancellationToken,
) -> Result<(), String> {
    let cancelled = shutdown.cancelled_owned();
    let result = if let Some(acceptor) = tls {
        axum::serve(
            GatewayTls {
                tcp,
                acceptor,
                pending: FuturesUnordered::new(),
            },
            router,
        )
        .with_graceful_shutdown(cancelled)
        .await
    } else {
        axum::serve(tcp, router)
            .with_graceful_shutdown(cancelled)
            .await
    };
    result.map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_listener_rejects_missing_or_unreadable_pem() {
        assert!(load(|_| None).is_err());
        assert!(load(|_| Some(PathBuf::from("relative.pem"))).is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(load(|_| Some(dir.path().join("missing.pem"))).is_err());
    }
}
