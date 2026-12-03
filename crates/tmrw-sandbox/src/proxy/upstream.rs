//! The way out: asks the gate, resolves the name and connects.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::timeout;

use super::Client;
use super::blocked::BlockedLog;
use super::inject::{Injector, relay};
use super::tls::{Admission, Terminator};
use crate::{Blocked, Gate, Verdict};

/// Why [`Upstream::open`] gave no connection.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum OpenError {
    /// The gate refused the target, or the name cannot be resolved to a remote address.
    Denied(String),
    /// The target is allowed and resolved, but no address accepted the connection.
    Unreachable(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Denied(reason) | Self::Unreachable(reason) => f.write_str(reason),
        }
    }
}

pub(super) struct Upstream {
    gate: Arc<dyn Gate>,
    blocked: BlockedLog,
    /// `tlsTerminate`, when the settings turn it on.
    terminator: Option<Arc<Terminator>>,
    /// The credentials of `sandbox.credentials` to put back.
    injector: Injector,
    /// The hosts that running commands asked for (`allowed_domains` of a call): each entry goes
    /// when its command ends.
    granted: std::sync::Mutex<Vec<(u64, Vec<String>)>>,
    next_grant: std::sync::atomic::AtomicU64,
}

impl Upstream {
    /// Opens `hosts` to every connection until [`Self::revoke`] is called with the number.
    pub fn grant(&self, hosts: Vec<String>) -> u64 {
        let id = self
            .next_grant
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.granted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((id, hosts));
        id
    }

    pub fn revoke(&self, id: u64) {
        self.granted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(grant, _)| *grant != id);
    }

    fn granted(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.granted
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .flat_map(|(_, hosts)| hosts)
            .any(|entry| match entry.strip_prefix("*.") {
                Some(suffix) => host.ends_with(&format!(".{suffix}")),
                None => *entry == host,
            })
    }

    pub fn new(
        gate: Arc<dyn Gate>,
        terminator: Option<Arc<Terminator>>,
        injector: Injector,
    ) -> Self {
        Self {
            gate,
            blocked: BlockedLog::default(),
            terminator,
            injector,
            granted: Default::default(),
            next_grant: Default::default(),
        }
    }

    /// What becomes of a tunnel to `host`, decided before it opens.
    pub fn admit(&self, host: &str) -> Admission {
        match &self.terminator {
            Some(terminator) => terminator.admit(host),
            None => Admission::Opaque,
        }
    }

    /// Relays an open tunnel between `client` and `host`. A terminated one whose client starts
    /// a TLS handshake (within two seconds: a protocol where the server speaks first passes
    /// through, and frees its place) is read, the credentials put back.
    pub async fn tunnel(
        &self,
        host: &str,
        admission: Admission,
        mut client: Client,
        mut stream: TcpStream,
    ) -> std::io::Result<()> {
        if let (Some(terminator), Admission::Terminated(admitted)) = (&self.terminator, admission) {
            let hello = timeout(Duration::from_secs(2), client.fill_buf())
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|bytes| bytes.first().copied());
            if hello == Some(0x16) {
                let swaps = self.injector.swaps(host, true);
                return terminator.relay(&admitted, &swaps, client, stream).await;
            }
        }
        copy_bidirectional(&mut client, &mut stream).await?;
        Ok(())
    }

    /// Sends a plain HTTP request whose head is `head` and relays the exchange; the credentials
    /// are put back only where `allowPlaintextInject` lets them travel in cleartext.
    pub async fn plain(
        &self,
        host: &str,
        head: String,
        client: Client,
        mut stream: TcpStream,
    ) -> std::io::Result<()> {
        let swaps = self.injector.swaps(host, false);
        let mut head = head.into_bytes();
        swaps.apply(&mut head);
        stream.write_all(&head).await?;
        match swaps.is_empty() {
            true => {
                let (mut client, mut stream) = (client, stream);
                copy_bidirectional(&mut client, &mut stream).await?;
                Ok(())
            }
            false => relay(&swaps, client, stream).await,
        }
    }

    pub fn blocked(&self) -> &BlockedLog {
        &self.blocked
    }

    /// Refuses or connects: the stream is the tunnel when it is `Ok`. A refusal by the gate is
    /// logged.
    pub async fn open(&self, host: &str, port: u16) -> Result<TcpStream, OpenError> {
        if !self.granted(host)
            && let Verdict::Deny(reason) = self.gate.check(host, port).await
        {
            self.blocked.record(Blocked {
                host: host.to_string(),
                port,
                reason: reason.clone(),
            });
            return Err(OpenError::Denied(reason));
        }
        let addresses = resolve(host, port).await.map_err(OpenError::Denied)?;
        let mut last = String::from("no address");
        for address in addresses {
            match timeout(Duration::from_secs(15), TcpStream::connect(address)).await {
                Ok(Ok(stream)) => return Ok(stream),
                Ok(Err(error)) => last = error.to_string(),
                Err(_) => last = "timed out".into(),
            }
        }
        Err(OpenError::Unreachable(format!(
            "cannot connect to {host}:{port}: {last}"
        )))
    }
}

/// Addresses to connect to. A name that only resolves to a local address is refused, as it
/// would reach the host itself; `localhost` and an IP written out are the user's choice, and
/// the gate has already decided on them.
async fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let host = host.trim_matches(['[', ']']);
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let addresses = lookup_host((host, port))
        .await
        .map_err(|error| format!("cannot resolve {host}: {error}"))?
        .collect::<Vec<_>>();
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        return Ok(addresses);
    }
    let remote = addresses
        .into_iter()
        .filter(|address| !is_local(address.ip()))
        .collect::<Vec<_>>();
    match remote.is_empty() {
        true => Err(format!("{host} resolves to a local address only")),
        false => Ok(remote),
    }
}

fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_unspecified() || ip.is_link_local(),
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || (ip.segments()[0] & 0xffc0) == 0xfe80
                || ip.to_ipv4_mapped().is_some_and(|ip| is_local(ip.into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Closed;

    impl Gate for Closed {
        fn check<'a>(&'a self, host: &'a str, _: u16) -> crate::Checking<'a> {
            Box::pin(std::future::ready(match host {
                "127.0.0.2" => Verdict::Allow,
                _ => Verdict::Deny("closed".into()),
            }))
        }
    }

    #[tokio::test]
    async fn a_name_that_resolves_to_this_machine_is_refused_but_localhost_is_not() {
        assert!(resolve("localhost", 80).await.is_ok());
        assert!(resolve("127.0.0.1", 80).await.is_ok());
        assert!(is_local("::ffff:127.0.0.1".parse().unwrap()));
        assert!(is_local("169.254.169.254".parse().unwrap()));
        assert!(!is_local("10.0.0.1".parse().unwrap()));
    }

    #[tokio::test]
    async fn a_refusal_and_a_failed_connection_are_told_apart() {
        let upstream = Upstream::new(Arc::new(Closed), None, Injector::default());
        let denied = upstream.open("example.com", 80).await.unwrap_err();
        assert_eq!(denied, OpenError::Denied("closed".into()));
        // Nothing listens on port 1 of `127.0.0.2`.
        let unreachable = upstream.open("127.0.0.2", 1).await.unwrap_err();
        assert!(
            matches!(unreachable, OpenError::Unreachable(_)),
            "{unreachable:?}"
        );
        assert!(
            unreachable
                .to_string()
                .starts_with("cannot connect to 127.0.0.2:1: ")
        );
        assert_eq!(upstream.blocked().since(Default::default()).len(), 1);
    }
}
