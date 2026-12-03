//! The real credentials put back in the requests: each sentinel the commands send to a host its
//! entry allows becomes the real value, of the same length, so lengths and offsets hold.

use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

use super::aws;
use crate::credentials::{Secret, Signer, Sigv4Shapes, replace_all};

/// The secrets of `sandbox.credentials` and whether they may travel in cleartext.
#[derive(Debug, Default)]
pub(crate) struct Injector {
    secrets: Vec<Secret>,
    plaintext: bool,
    signers: Vec<Signer>,
    sigv4: Sigv4Shapes,
}

/// The sentinels to replace on one connection, each with its real value, and the AWS keys to
/// re-sign the requests of.
#[derive(Debug, Default, Clone)]
pub(crate) struct Swaps {
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
    pub(super) aws: Option<aws::Resigner>,
}

impl Injector {
    pub fn new(secrets: Vec<Secret>, plaintext: bool) -> Self {
        Self {
            secrets,
            plaintext,
            ..Self::default()
        }
    }

    /// The AWS keys of `awsPairs` and the shapes of `sigv4`.
    pub fn with_signers(self, signers: Vec<Signer>, sigv4: Sigv4Shapes) -> Self {
        Self {
            signers,
            sigv4,
            ..self
        }
    }

    /// The swaps for a connection to `host`: TLS-terminated, or plain HTTP when
    /// `allowPlaintextInject` lets it.
    pub fn swaps(&self, host: &str, encrypted: bool) -> Swaps {
        if !encrypted && !self.plaintext {
            return Swaps::default();
        }
        let allowed = |hosts: &Option<Vec<String>>| {
            hosts
                .as_ref()
                .is_none_or(|hosts| hosts.iter().any(|pattern| host_matches(pattern, host)))
        };
        let signers: Vec<_> = self
            .signers
            .iter()
            .filter(|signer| allowed(&signer.hosts))
            .cloned()
            .collect();
        Swaps {
            pairs: self
                .secrets
                .iter()
                .filter(|secret| allowed(&secret.hosts))
                .map(|secret| (secret.sentinel.clone(), secret.real.clone()))
                .collect(),
            aws: (!signers.is_empty()).then(|| aws::Resigner::new(host, signers, self.sigv4)),
        }
    }
}

impl Swaps {
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty() && self.aws.is_none()
    }

    pub fn apply(&self, bytes: &mut [u8]) {
        for (sentinel, real) in &self.pairs {
            replace_all(bytes, sentinel, real);
        }
    }

    /// How many bytes at the end of `bytes` may begin a sentinel, to wait for the rest.
    fn pending(&self, bytes: &[u8]) -> usize {
        self.pairs
            .iter()
            .map(|(sentinel, _)| {
                (1..sentinel.len().min(bytes.len() + 1))
                    .rev()
                    .find(|len| bytes.ends_with(&sentinel[..*len]))
                    .unwrap_or(0)
            })
            .max()
            .unwrap_or(0)
    }

    /// Copies `reader` to `writer` with the swaps made, then shuts `writer` down. A tail that may
    /// begin a sentinel waits for the next bytes, at most 100 ms.
    pub async fn pump<R, W>(&self, mut reader: R, mut writer: W) -> io::Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut buffer = vec![0u8; 16 * 1024];
        let mut held: Vec<u8> = Vec::new();
        loop {
            let read = match held.is_empty() {
                true => reader.read(&mut buffer).await?,
                false => {
                    match timeout(Duration::from_millis(100), reader.read(&mut buffer)).await {
                        Ok(read) => read?,
                        Err(_) => {
                            writer.write_all(&held).await?;
                            held.clear();
                            continue;
                        }
                    }
                }
            };
            if read == 0 {
                writer.write_all(&held).await?;
                break;
            }
            held.extend_from_slice(&buffer[..read]);
            self.apply(&mut held);
            let keep = self.pending(&held);
            let ready = held.len() - keep;
            writer.write_all(&held[..ready]).await?;
            held.drain(..ready);
        }
        writer.shutdown().await
    }
}

/// Relays `client` and `server`, the swaps made on what the client sends.
pub(crate) async fn relay<C, S>(swaps: &Swaps, client: C, server: S) -> io::Result<()>
where
    C: AsyncRead + AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    if let Some(resigner) = &swaps.aws {
        return resigner.relay(swaps, client, server).await;
    }
    let (client_read, mut client_write) = tokio::io::split(client);
    let (server_read, server_write) = tokio::io::split(server);
    let upload = swaps.pump(client_read, server_write);
    let download = async move {
        let mut server_read = server_read;
        tokio::io::copy(&mut server_read, &mut client_write).await?;
        client_write.shutdown().await
    };
    tokio::try_join!(upload, download).map(|_| ())
}

/// `example.com` matches itself and its subdomains, `*.example.com` its subdomains only; a
/// `:port` suffix is left aside.
pub(crate) fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    let pattern = match pattern.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name.to_owned(),
        _ => pattern,
    };
    let pattern = pattern.trim_end_matches('.');
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    match pattern.strip_prefix("*.") {
        Some(parent) => host.ends_with(&format!(".{parent}")),
        None => pattern == "*" || host == pattern || host.ends_with(&format!(".{pattern}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_sentinel_split_across_reads_is_swapped() {
        let swaps = Swaps {
            pairs: vec![(b"SENTINEL".to_vec(), b"realreal".to_vec())],
            aws: None,
        };
        let (mut write, read) = tokio::io::duplex(64);
        let (out_write, mut out_read) = tokio::io::duplex(64);
        let pump = tokio::spawn(async move { swaps.pump(read, out_write).await });
        write.write_all(b"Authorization: SENT").await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        write.write_all(b"INEL\r\n").await.unwrap();
        drop(write);
        let mut text = String::new();
        out_read.read_to_string(&mut text).await.unwrap();
        pump.await.unwrap().unwrap();
        assert_eq!(text, "Authorization: realreal\r\n");
    }
}
