//! What a gateway or a corporate network needs of the HTTP client of every adapter, read from
//! the environment as Claude Code 2.1.330 reads it (llm-gateway, network-config):
//! `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` (reqwest honours them itself),
//! `NODE_EXTRA_CA_CERTS` (a PEM file of authorities added to the store), and
//! `CLAUDE_CODE_CERT_STORE` (`system` adds the OS bundle), `CLAUDE_CODE_CLIENT_CERT` and `CLAUDE_CODE_CLIENT_KEY` (mutual TLS, `CLAUDE_CODE_CLIENT_KEY_PASSPHRASE` for an encrypted key),
//! `CLAUDE_CODE_PROXY_URL` (a proxy for every scheme).

use std::time::Duration;

/// A client builder for an adapter, with the authorities and the client certificate of the
/// environment. A file that cannot be read or parsed is left out with a warning: the requests
/// then fail as they would have.
pub(crate) fn client() -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(30));
    if let Some(path) = var("NODE_EXTRA_CA_CERTS") {
        match std::fs::read(&path)
            .map_err(|error| error.to_string())
            .and_then(|pem| {
                reqwest::Certificate::from_pem_bundle(&pem).map_err(|error| error.to_string())
            }) {
            Ok(certificates) => {
                for certificate in certificates {
                    builder = builder.add_root_certificate(certificate);
                }
            }
            Err(error) => tracing::warn!(path, %error, "NODE_EXTRA_CA_CERTS left out"),
        }
    }
    if var("CLAUDE_CODE_CERT_STORE").is_some_and(|value| {
        value
            .split(',')
            .any(|store| store.trim().eq_ignore_ascii_case("system"))
    }) {
        const BUNDLES: [&str; 3] = [
            "/etc/ssl/certs/ca-certificates.crt",
            "/etc/pki/tls/certs/ca-bundle.crt",
            "/etc/ssl/cert.pem",
        ];
        if let Some(certificates) = BUNDLES
            .iter()
            .find_map(|path| std::fs::read(path).ok())
            .and_then(|pem| reqwest::Certificate::from_pem_bundle(&pem).ok())
        {
            for certificate in certificates {
                builder = builder.add_root_certificate(certificate);
            }
        } else {
            tracing::warn!("CLAUDE_CODE_CERT_STORE: no system bundle found");
        }
    }
    if let (Some(cert), Some(key)) = (
        var("CLAUDE_CODE_CLIENT_CERT"),
        var("CLAUDE_CODE_CLIENT_KEY"),
    ) {
        match [cert, key]
            .iter()
            .map(std::fs::read)
            .collect::<Result<Vec<_>, _>>()
            .and_then(|mut pems| {
                if let Some(passphrase) = var("CLAUDE_CODE_CLIENT_KEY_PASSPHRASE") {
                    pems[1] = decrypt_key(&pems[1], &passphrase)?;
                }
                Ok(pems)
            })
            .map_err(|error| error.to_string())
            .and_then(|pems| {
                reqwest::Identity::from_pem(&pems.concat()).map_err(|error| error.to_string())
            }) {
            Ok(identity) => builder = builder.identity(identity),
            Err(error) => tracing::warn!(%error, "CLAUDE_CODE_CLIENT_CERT left out"),
        }
    }
    if let Some(url) = var("CLAUDE_CODE_PROXY_URL") {
        match reqwest::Proxy::all(&url) {
            Ok(proxy) => builder = builder.proxy(proxy),
            Err(error) => tracing::warn!(%error, "CLAUDE_CODE_PROXY_URL left out"),
        }
    }
    builder
}

/// The PEM of a key encrypted with `passphrase`, in clear, through `openssl pkey` (the
/// passphrase goes by the environment of the child, never by its arguments).
fn decrypt_key(pem: &[u8], passphrase: &str) -> std::io::Result<Vec<u8>> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut child = Command::new("openssl")
        .args(["pkey", "-passin", "env:TMRW_KEY_PASSPHRASE"])
        .env("TMRW_KEY_PASSPHRASE", passphrase)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    child.stdin.take().expect("piped").write_all(pem)?;
    let output = child.wait_with_output()?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(std::io::Error::other("openssl could not decrypt the key"))
    }
}

/// A plain client with the same environment, for the OAuth and account calls.
pub(crate) fn plain() -> reqwest::Client {
    client().build().unwrap_or_default()
}

/// `ANTHROPIC_CUSTOM_HEADERS`: `Name: Value` lines, sent with every request to Anthropic.
pub(crate) fn custom_headers() -> Vec<(String, String)> {
    var("ANTHROPIC_CUSTOM_HEADERS")
        .map(|text| parse_headers(&text))
        .unwrap_or_default()
}

fn parse_headers(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .filter(|(name, _)| !name.is_empty())
        .collect()
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    #[test]
    fn custom_headers_are_name_value_lines() {
        assert_eq!(
            super::parse_headers("X-Team: core\nbroken\n Y-Key :  v:1 \n"),
            vec![
                ("X-Team".to_owned(), "core".to_owned()),
                ("Y-Key".to_owned(), "v:1".to_owned())
            ]
        );
    }
}
