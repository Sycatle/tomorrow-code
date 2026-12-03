//! `sandbox.network.tlsTerminate`: the proxy ends the TLS of a tunnel with a certificate its CA
//! signs for the host, and opens its own TLS connection to the host, so that it can read the
//! requests (and put back the credentials masked for the commands). The CA is the one the
//! settings name, or one made for the sandbox; the commands trust it through the variables of
//! [`Terminator::environment`].

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use super::inject::{Swaps, host_matches, relay};

/// How many tunnels are terminated at once without `maxTunnels`, as in Claude Code.
const DEFAULT_MAX_TUNNELS: usize = 256;

/// What `sandbox.network.tlsTerminate` says, for [`crate::Config::tls_terminate`].
#[derive(Debug, Clone, Default)]
pub struct TlsTerminate {
    ca: Option<(PathBuf, PathBuf)>,
    exclude_domains: Vec<String>,
    max_tunnels: Option<usize>,
}

impl TlsTerminate {
    /// `ca` is the certificate and the key of `caCertPath` and `caKeyPath`, if given.
    pub fn new(
        ca: Option<(PathBuf, PathBuf)>,
        exclude_domains: Vec<String>,
        max_tunnels: Option<usize>,
    ) -> Self {
        Self {
            ca,
            exclude_domains,
            max_tunnels,
        }
    }
}

/// The system bundles a command trusts besides the sandbox's CA, the first one found.
const SYSTEM_BUNDLES: [&str; 4] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

pub(crate) struct Terminator {
    issuer: Issuer<'static, KeyPair>,
    ca_der: CertificateDer<'static>,
    /// The CA alone, and the system bundle with the CA, in the runtime directory.
    ca_file: PathBuf,
    bundle_file: PathBuf,
    leaves: Mutex<HashMap<String, Arc<ServerConfig>>>,
    upstream: TlsConnector,
    exclude: Vec<String>,
    tunnels: Arc<Semaphore>,
}

/// What becomes of a tunnel to a host.
pub(crate) enum Admission {
    /// Terminated, holding its place under `maxTunnels`.
    Terminated(Admitted),
    /// An opaque byte tunnel: the host is excluded.
    Opaque,
    /// `maxTunnels` are already terminated: refused.
    Full,
}

impl Terminator {
    /// Loads or makes the CA, and writes the files the commands trust into `dir`.
    pub fn new(settings: &TlsTerminate, dir: &Path) -> Result<Self, String> {
        let (issuer, ca_pem) = match &settings.ca {
            Some((cert, key)) => {
                let read = |path: &Path| {
                    std::fs::read_to_string(path).map_err(|error| {
                        format!("tlsTerminate: cannot read {}: {error}", path.display())
                    })
                };
                let (cert_pem, key_pem) = (read(cert)?, read(key)?);
                let key = KeyPair::from_pem(&key_pem)
                    .map_err(|error| format!("tlsTerminate: caKeyPath is not a key: {error}"))?;
                let issuer = Issuer::from_ca_cert_pem(&cert_pem, key).map_err(|error| {
                    format!("tlsTerminate: caCertPath is not a certificate: {error}")
                })?;
                (issuer, cert_pem)
            }
            None => {
                let key = KeyPair::generate().map_err(|error| error.to_string())?;
                let mut params = CertificateParams::default();
                let mut name = DistinguishedName::new();
                name.push(DnType::CommonName, "tmrw sandbox CA");
                params.distinguished_name = name;
                params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
                params.key_usages = vec![
                    KeyUsagePurpose::KeyCertSign,
                    KeyUsagePurpose::CrlSign,
                    KeyUsagePurpose::DigitalSignature,
                ];
                let cert = params
                    .self_signed(&key)
                    .map_err(|error| error.to_string())?;
                (Issuer::new(params, key), cert.pem())
            }
        };
        let ca_der = pem_der(&ca_pem).ok_or("tlsTerminate: caCertPath holds no certificate")?;
        let ca_file = dir.join("ca.pem");
        let bundle_file = dir.join("ca-bundle.pem");
        let system = SYSTEM_BUNDLES
            .iter()
            .find_map(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        let write = |path: &Path, text: &str| {
            std::fs::write(path, text)
                .map_err(|error| format!("tlsTerminate: cannot write {}: {error}", path.display()))
        };
        write(&ca_file, &ca_pem)?;
        write(&bundle_file, &format!("{system}\n{ca_pem}"))?;

        let mut roots = RootCertStore::empty();
        for cert in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(cert);
        }
        let mut client = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        client.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            issuer,
            ca_der,
            ca_file,
            bundle_file,
            leaves: Mutex::new(HashMap::new()),
            upstream: TlsConnector::from(Arc::new(client)),
            exclude: settings.exclude_domains.clone(),
            tunnels: Arc::new(Semaphore::new(
                settings.max_tunnels.unwrap_or(DEFAULT_MAX_TUNNELS),
            )),
        })
    }

    /// The variables that make the commands trust the CA: the CA alone for Node, the system
    /// bundle with it for the others, which replace the system's.
    pub fn environment(&self) -> Vec<(&'static str, String)> {
        let bundle = self.bundle_file.display().to_string();
        let mut vars: Vec<_> = [
            "SSL_CERT_FILE",
            "REQUESTS_CA_BUNDLE",
            "CURL_CA_BUNDLE",
            "GIT_SSL_CAINFO",
            "AWS_CA_BUNDLE",
            "PIP_CERT",
            "CARGO_HTTP_CAINFO",
        ]
        .into_iter()
        .map(|name| (name, bundle.clone()))
        .collect();
        vars.push(("NODE_EXTRA_CA_CERTS", self.ca_file.display().to_string()));
        vars
    }

    /// Whether the tunnel to `host` is terminated: the host is not excluded and a place is free
    /// under `maxTunnels` (excluded hosts do not count). The place is taken before the first
    /// bytes are seen, as in Claude Code.
    pub fn admit(&self, host: &str) -> Admission {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if self
            .exclude
            .iter()
            .any(|domain| host_matches(domain, &host))
        {
            return Admission::Opaque;
        }
        match self.tunnels.clone().try_acquire_owned() {
            Ok(permit) => Admission::Terminated(Admitted {
                host,
                _permit: permit,
            }),
            Err(_) => Admission::Full,
        }
    }

    /// Ends the TLS of `client` and relays its exchange with `host` over a TLS connection of the
    /// proxy's own, which checks the host's certificate.
    /// `swaps` are made on what the client sends.
    pub async fn relay<C>(
        &self,
        admitted: &Admitted,
        swaps: &Swaps,
        client: C,
        upstream: TcpStream,
    ) -> io::Result<()>
    where
        C: AsyncRead + AsyncWrite + Unpin,
    {
        let host = admitted.host.as_str();
        let config = self.leaf(host)?;
        let client = TlsAcceptor::from(config).accept(client).await?;
        let name = ServerName::try_from(host.to_owned())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let server = self.upstream.connect(name, upstream).await?;
        relay(swaps, client, server).await
    }

    /// The server side for `host`, its certificate signed by the CA, made once per host.
    fn leaf(&self, host: &str) -> io::Result<Arc<ServerConfig>> {
        let mut leaves = self
            .leaves
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(config) = leaves.get(host) {
            return Ok(config.clone());
        }
        let other = |error: String| io::Error::other(format!("tlsTerminate: {error}"));
        let key = KeyPair::generate().map_err(|error| other(error.to_string()))?;
        let mut params = CertificateParams::new(vec![host.to_owned()])
            .map_err(|error| other(error.to_string()))?;
        params.distinguished_name.push(DnType::CommonName, host);
        let cert = params
            .signed_by(&key, &self.issuer)
            .map_err(|error| other(error.to_string()))?;
        let private = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| other(error.to_string()))?
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone(), self.ca_der.clone()], private)
            .map_err(|error| other(error.to_string()))?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let config = Arc::new(config);
        leaves.insert(host.to_owned(), config.clone());
        Ok(config)
    }
}

/// A tunnel the terminator takes, holding its place under `maxTunnels`.
pub(crate) struct Admitted {
    host: String,
    _permit: OwnedSemaphorePermit,
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The DER of the first certificate of a PEM text.
fn pem_der(pem: &str) -> Option<CertificateDer<'static>> {
    use rustls::pki_types::pem::PemObject as _;
    CertificateDer::from_pem_slice(pem.as_bytes()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_domains_match_the_host_and_its_subdomains() {
        assert!(host_matches("example.com", "example.com"));
        assert!(host_matches("example.com", "api.example.com"));
        assert!(!host_matches("*.example.com", "example.com"));
        assert!(host_matches("*.example.com", "a.example.com"));
        assert!(!host_matches("example.com", "badexample.com"));
    }

    #[test]
    fn a_generated_ca_signs_a_leaf_and_writes_the_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let terminator = Terminator::new(&TlsTerminate::default(), dir.path()).unwrap();
        assert!(terminator.leaf("example.com").is_ok());
        let bundle = std::fs::read_to_string(dir.path().join("ca-bundle.pem")).unwrap();
        assert!(bundle.ends_with(&std::fs::read_to_string(dir.path().join("ca.pem")).unwrap()));
    }
}
