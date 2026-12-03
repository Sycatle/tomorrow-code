//! AWS SigV4 re-signing: the commands sign with a sentinel secret key, the proxy reads each
//! request of the tunnel, swaps the sentinels for the real values and signs it again with the
//! real secret, as Claude Code 2.1.330 does. STS and IAM calls are re-signed only for
//! `GetCallerIdentity`, since the others can return credentials the sandbox cannot mask, unless
//! the access key id's entry names the host in `injectHosts`. The shapes it cannot re-sign
//! (streaming uploads, presigned URLs, SigV4A) follow `credentials.sigv4`.

use std::io;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

use super::inject::Swaps;
use crate::credentials::{Signer, Sigv4Shapes};

/// The largest body read to hash it.
const BODY_LIMIT: u64 = 64 * 1024 * 1024;
const HEAD_LIMIT: usize = 64 * 1024;

/// The AWS keys to re-sign for on one connection to `host`.
#[derive(Debug, Clone)]
pub(crate) struct Resigner {
    host: String,
    signers: Vec<Signer>,
    sigv4: Sigv4Shapes,
}

/// What becomes of one request.
enum Outcome {
    /// Sent with this head.
    Send(Vec<u8>),
    /// Answered with a 403 that says why.
    Refuse(String),
}

impl Resigner {
    pub fn new(host: &str, signers: Vec<Signer>, sigv4: Sigv4Shapes) -> Self {
        Self {
            host: host.to_ascii_lowercase(),
            signers,
            sigv4,
        }
    }

    /// Relays `client` and `server` request by request, each re-signed when a masked key
    /// signed it. A chunked body ends the reading of requests: the rest of the connection only
    /// gets the swaps.
    pub async fn relay<C, S>(&self, swaps: &Swaps, client: C, server: S) -> io::Result<()>
    where
        C: AsyncRead + AsyncWrite + Unpin,
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let (client_read, client_write) = tokio::io::split(client);
        let (mut server_read, mut server_write) = tokio::io::split(server);
        let client_write = Arc::new(Mutex::new(client_write));
        let answers = client_write.clone();
        let download = async move {
            let mut buffer = vec![0u8; 16 * 1024];
            loop {
                let read = server_read.read(&mut buffer).await?;
                let mut client = answers.lock().await;
                if read == 0 {
                    return client.shutdown().await;
                }
                client.write_all(&buffer[..read]).await?;
            }
        };
        let upload = async move {
            let mut reader = BufReader::new(client_read);
            loop {
                let Some(mut head) = read_head(&mut reader).await? else {
                    return server_write.shutdown().await;
                };
                swaps.apply(&mut head);
                let text = String::from_utf8_lossy(&head).into_owned();
                let request = Request::parse(&text);
                let chunked = request.as_ref().is_some_and(Request::chunked);
                let length = request.as_ref().map_or(0, Request::content_length);
                if length > BODY_LIMIT {
                    return refuse(&client_write, "the request body is too large to re-sign").await;
                }
                let mut body = vec![0u8; usize::try_from(length).unwrap_or(0)];
                reader.read_exact(&mut body).await?;
                swaps.apply(&mut body);
                let outcome = match &request {
                    Some(request) => self.outcome(request, &body, chunked),
                    None => Outcome::Send(head.clone()),
                };
                match outcome {
                    Outcome::Send(head) => {
                        server_write.write_all(&head).await?;
                        server_write.write_all(&body).await?;
                    }
                    Outcome::Refuse(why) => return refuse(&client_write, &why).await,
                }
                if chunked {
                    return swaps.pump(reader, server_write).await;
                }
            }
        };
        tokio::try_join!(upload, download).map(|_| ())
    }

    /// The head to send for `request`, re-signed when one of the keys signed it.
    fn outcome(&self, request: &Request, body: &[u8], chunked: bool) -> Outcome {
        let unchanged = Outcome::Send(request.render(None).into_bytes());
        let mine = |key_id: &str| {
            self.signers.iter().find(|signer| {
                key_id.as_bytes() == signer.key_id.0 || key_id.as_bytes() == signer.key_id.1
            })
        };
        let Some(authorization) = request.header("authorization") else {
            // A presigned URL carries its signature in the query.
            let presigned = request.target.contains("X-Amz-Signature=")
                && self.signers.iter().any(|signer| {
                    let target = request.target.as_bytes();
                    contains(target, &signer.key_id.0) || contains(target, &signer.key_id.1)
                });
            return match presigned && !self.sigv4.presigned {
                true => Outcome::Refuse(
                    "a presigned AWS URL signed with a masked key cannot be re-signed \
                     (credentials.sigv4.presigned is \"deny\")"
                        .to_owned(),
                ),
                false => unchanged,
            };
        };
        if authorization.starts_with("AWS4-ECDSA-P256-SHA256") {
            let masked = self.signers.iter().any(|signer| {
                contains(authorization.as_bytes(), &signer.key_id.0)
                    || contains(authorization.as_bytes(), &signer.key_id.1)
            });
            return match masked && !self.sigv4.sigv4a {
                true => Outcome::Refuse(
                    "a SigV4A request signed with a masked key cannot be re-signed \
                     (credentials.sigv4.sigv4a is \"deny\")"
                        .to_owned(),
                ),
                false => unchanged,
            };
        }
        let Some(signed) = Authorization::parse(authorization) else {
            return unchanged;
        };
        let Some(signer) = mine(&signed.key_id) else {
            return unchanged;
        };
        if matches!(signed.service.as_str(), "sts" | "iam") {
            let action = request
                .query("Action")
                .or_else(|| form_value(body, "Action"))
                .unwrap_or_default();
            let named = signer.hosts.as_ref().is_some_and(|hosts| {
                hosts
                    .iter()
                    .any(|host| host.eq_ignore_ascii_case(&self.host))
            });
            if action != "GetCallerIdentity" && !named {
                return Outcome::Refuse(format!(
                    "the sandbox signs only GetCallerIdentity for AWS {} (this is {}), since \
                     other calls can return credentials it cannot mask; to allow it, add {} to \
                     injectHosts on the access key id's entry",
                    signed.service.to_ascii_uppercase(),
                    if action.is_empty() {
                        "another call"
                    } else {
                        &action
                    },
                    self.host
                ));
            }
        }
        let payload = match request.header("x-amz-content-sha256") {
            Some(hash) if hash.starts_with("STREAMING-") => {
                return match self.sigv4.streaming {
                    true => unchanged,
                    false => Outcome::Refuse(
                        "an aws-chunked streaming upload signed with a masked key cannot be \
                         re-signed (credentials.sigv4.streaming is \"deny\")"
                            .to_owned(),
                    ),
                };
            }
            Some(hash) => hash.to_owned(),
            None if chunked => {
                return Outcome::Refuse(
                    "a chunked AWS request without x-amz-content-sha256 cannot be re-signed"
                        .to_owned(),
                );
            }
            None => hex(&Sha256::digest(body)),
        };
        let Some(date) = request.header("x-amz-date") else {
            return Outcome::Refuse("an AWS request without x-amz-date cannot be re-signed".into());
        };
        let mut request = request.clone();
        let mut signed_headers = signed.signed_headers.clone();
        if let Some((_, token)) = &signer.token {
            let token = String::from_utf8_lossy(token).into_owned();
            request.set_header("X-Amz-Security-Token", &token);
            if !signed_headers
                .iter()
                .any(|name| name == "x-amz-security-token")
            {
                signed_headers.push("x-amz-security-token".to_owned());
                signed_headers.sort();
            }
        }
        let canonical = format!(
            "{}\n{}\n{}\n{}\n{}\n{payload}",
            request.method,
            request.canonical_uri(&signed.service),
            request.canonical_query(),
            request.canonical_headers(&signed_headers),
            signed_headers.join(";"),
        );
        let scope = format!(
            "{}/{}/{}/aws4_request",
            signed.date, signed.region, signed.service
        );
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let mut key = hmac(
            &[b"AWS4", signer.secret.as_slice()].concat(),
            signed.date.as_bytes(),
        );
        for part in [&signed.region, &signed.service, "aws4_request"] {
            key = hmac(&key, part.as_bytes());
        }
        let signature = hex(&hmac(&key, to_sign.as_bytes()));
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={}, Signature={signature}",
            String::from_utf8_lossy(&signer.key_id.1),
            signed_headers.join(";")
        );
        Outcome::Send(request.render(Some(&authorization)).into_bytes())
    }
}

async fn refuse<W: AsyncWrite + Unpin>(client: &Mutex<W>, why: &str) -> io::Result<()> {
    let message = format!("tmrw sandbox: {why}");
    let response = format!(
        "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{message}",
        message.len()
    );
    let mut client = client.lock().await;
    client.write_all(response.as_bytes()).await?;
    client.shutdown().await
}

/// The head of the next request, up to the empty line; `None` at the end of the stream.
async fn read_head<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> io::Result<Option<Vec<u8>>> {
    let mut head = Vec::new();
    loop {
        let before = head.len();
        if reader.read_until(b'\n', &mut head).await? == 0 {
            return match head.is_empty() {
                true => Ok(None),
                false => Err(io::ErrorKind::UnexpectedEof.into()),
            };
        }
        if head.len() > HEAD_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let line = &head[before..];
        if (line == b"\r\n" || line == b"\n") && before > 0 {
            return Ok(Some(head));
        }
    }
}

#[derive(Debug, Clone)]
struct Request {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
}

impl Request {
    fn parse(head: &str) -> Option<Self> {
        let mut lines = head.lines();
        let mut words = lines.next()?.split_whitespace();
        let (method, target, version) = (words.next()?, words.next()?, words.next()?);
        let headers = lines
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_owned(), value.trim().to_owned()))
            .collect();
        Some(Self {
            method: method.to_owned(),
            target: target.to_owned(),
            version: version.to_owned(),
            headers,
        })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn set_header(&mut self, name: &str, value: &str) {
        match self
            .headers
            .iter_mut()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
        {
            Some(header) => header.1 = value.to_owned(),
            None => self.headers.push((name.to_owned(), value.to_owned())),
        }
    }

    fn content_length(&self) -> u64 {
        self.header("content-length")
            .and_then(|length| length.parse().ok())
            .unwrap_or(0)
    }

    fn chunked(&self) -> bool {
        self.header("transfer-encoding")
            .is_some_and(|encoding| encoding.to_ascii_lowercase().contains("chunked"))
    }

    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("/")
    }

    fn query(&self, name: &str) -> Option<String> {
        let (_, query) = self.target.split_once('?')?;
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.to_owned())
    }

    /// The path as SigV4 signs it: as sent for S3, encoded once more for the other services.
    fn canonical_uri(&self, service: &str) -> String {
        let path = match self.path() {
            "" => "/",
            path => path,
        };
        match service {
            "s3" => path.to_owned(),
            _ => uri_encode(path, false),
        }
    }

    fn canonical_query(&self) -> String {
        let Some((_, query)) = self.target.split_once('?') else {
            return String::new();
        };
        let mut pairs: Vec<(&str, &str)> = query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
            .collect();
        pairs.sort();
        pairs
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&")
    }

    fn canonical_headers(&self, names: &[String]) -> String {
        names
            .iter()
            .map(|name| {
                let values: Vec<String> = self
                    .headers
                    .iter()
                    .filter(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.split_whitespace().collect::<Vec<_>>().join(" "))
                    .collect();
                format!("{name}:{}\n", values.join(","))
            })
            .collect()
    }

    /// The head as sent, with `authorization` in place of the client's.
    fn render(&self, authorization: Option<&str>) -> String {
        let mut text = format!("{} {} {}\r\n", self.method, self.target, self.version);
        for (name, value) in &self.headers {
            let value = match authorization {
                Some(authorization) if name.eq_ignore_ascii_case("authorization") => authorization,
                _ => value,
            };
            text.push_str(&format!("{name}: {value}\r\n"));
        }
        text.push_str("\r\n");
        text
    }
}

/// `AWS4-HMAC-SHA256 Credential=AKID/date/region/service/aws4_request, SignedHeaders=a;b, ...`
struct Authorization {
    key_id: String,
    date: String,
    region: String,
    service: String,
    signed_headers: Vec<String>,
}

impl Authorization {
    fn parse(header: &str) -> Option<Self> {
        let rest = header.strip_prefix("AWS4-HMAC-SHA256")?.trim();
        let field = |name: &str| {
            rest.split(',')
                .map(str::trim)
                .find_map(|part| part.strip_prefix(name))
        };
        let mut credential = field("Credential=")?.split('/');
        let (key_id, date, region, service) = (
            credential.next()?,
            credential.next()?,
            credential.next()?,
            credential.next()?,
        );
        Some(Self {
            key_id: key_id.to_owned(),
            date: date.to_owned(),
            region: region.to_owned(),
            service: service.to_owned(),
            signed_headers: field("SignedHeaders=")?
                .split(';')
                .map(str::to_ascii_lowercase)
                .collect(),
        })
    }
}

/// The value of `name` in a form-encoded body.
fn form_value(body: &[u8], name: &str) -> Option<String> {
    std::str::from_utf8(body)
        .ok()?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.to_owned())
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// SigV4's encoding: unreserved characters kept, `/` kept in a path.
fn uri_encode(text: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b'/' if !encode_slash => out.push('/'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    const BLOCK: usize = 64;
    let mut block = [0u8; BLOCK];
    match key.len() > BLOCK {
        true => block[..32].copy_from_slice(&Sha256::digest(key)),
        false => block[..key.len()].copy_from_slice(key),
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|byte| byte ^ 0x36));
    inner.update(data);
    let mut outer = Sha256::new();
    outer.update(block.map(|byte| byte ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example of AWS's SigV4 documentation (`GetSessionToken` on IAM, `us-east-1`).
    #[test]
    fn the_signing_key_follows_the_documented_derivation() {
        let secret = b"wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
        let mut key = hmac(&[b"AWS4".as_slice(), secret].concat(), b"20150830");
        for part in ["us-east-1", "iam", "aws4_request"] {
            key = hmac(&key, part.as_bytes());
        }
        assert_eq!(
            hex(&key),
            "c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9"
        );
    }

    #[test]
    fn the_authorization_header_is_read() {
        let signed = Authorization::parse(
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request, \
             SignedHeaders=content-type;host;x-amz-date, Signature=abc",
        )
        .unwrap();
        assert_eq!(signed.key_id, "AKIDEXAMPLE");
        assert_eq!(signed.service, "iam");
        assert_eq!(
            signed.signed_headers,
            ["content-type", "host", "x-amz-date"]
        );
    }
}
