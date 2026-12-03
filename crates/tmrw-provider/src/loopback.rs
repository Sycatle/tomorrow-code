//! The native logins of ChatGPT and Google: OAuth with PKCE, a redirect to a port of this machine,
//! and the code pasted by hand when the browser cannot reach it (a remote shell). Experimental,
//! as the Gemini CLI login is.

use crate::Secret;
use crate::auth::{OAuthTokens, auth_error, now_ms};
use crate::{ErrorKind, ProviderError};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const WAIT: Duration = Duration::from_secs(300);

/// A public OAuth client of a CLI, and what its login asks.
#[derive(Debug, Clone)]
pub(crate) struct OAuthApp {
    pub authorize_url: &'static str,
    pub token_url: String,
    pub client_id: &'static str,
    pub client_secret: Option<&'static str>,
    pub scope: &'static str,
    /// The port of the redirect; 0 takes a free one.
    pub port: u16,
    /// `localhost` or `127.0.0.1`, as the client is registered.
    pub host: &'static str,
    pub path: &'static str,
    pub extra: &'static [(&'static str, &'static str)],
}

impl OAuthApp {
    /// Codex's client: redirect on `localhost:1455`.
    pub(crate) fn chatgpt(token_url: String) -> Self {
        Self {
            authorize_url: "https://auth.openai.com/oauth/authorize",
            token_url,
            client_id: "app_EMoamEEZ73f0CkXaXp7hrann",
            client_secret: None,
            scope: "openid profile email offline_access",
            port: 1455,
            host: "localhost",
            path: "/auth/callback",
            extra: &[
                ("id_token_add_organizations", "true"),
                ("codex_cli_simplified_flow", "true"),
                ("originator", "codex_cli_rs"),
            ],
        }
    }

    /// The Gemini CLI's client: redirect on a free port of `127.0.0.1`.
    pub(crate) fn google(token_url: String, id: &'static str, secret: &'static str) -> Self {
        Self {
            authorize_url: "https://accounts.google.com/o/oauth2/v2/auth",
            token_url,
            client_id: id,
            client_secret: Some(secret),
            scope: "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile",
            port: 0,
            host: "127.0.0.1",
            path: "/oauth2callback",
            extra: &[("access_type", "offline"), ("prompt", "consent")],
        }
    }

    /// Runs the login: `paste` gets the URL to open and returns what the user pastes, the code or
    /// the whole address the browser was sent to. Whichever comes first, the redirect or the
    /// paste, ends it.
    pub(crate) async fn login(
        &self,
        http: &reqwest::Client,
        paste: impl FnOnce(&str) -> io::Result<String> + Send + 'static,
    ) -> Result<OAuthTokens, ProviderError> {
        let listener = TcpListener::bind(("127.0.0.1", self.port))
            .await
            .map_err(|error| auth_error(format!("cannot listen for the redirect: {error}")))?;
        let port = listener
            .local_addr()
            .map_err(|error| auth_error(format!("cannot listen for the redirect: {error}")))?
            .port();
        let redirect = format!("http://{}:{port}{}", self.host, self.path);
        let verifier = random(64)?;
        let state = random(32)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut params = vec![
            ("response_type", "code"),
            ("client_id", self.client_id),
            ("redirect_uri", redirect.as_str()),
            ("scope", self.scope),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", state.as_str()),
        ];
        params.extend_from_slice(self.extra);
        let url = reqwest::Url::parse_with_params(self.authorize_url, params)
            .map_err(|error| auth_error(format!("invalid authorize URL: {error}")))?;
        let (typed, mut pasted) = tokio::sync::mpsc::channel(1);
        let url = String::from(url);
        let shown = url.clone();
        // A thread of its own: a read of the terminal that nobody answers must not hold the exit.
        std::thread::spawn(move || {
            let _ = typed.blocking_send(paste(&shown));
        });
        let code = tokio::select! {
            code = self.redirected(&listener, &state) => code?,
            line = pasted.recv() => {
                let line = line
                    .ok_or_else(|| auth_error("no code was pasted"))?
                    .map_err(|error| auth_error(format!("cannot read the code: {error}")))?;
                code_of(&line, &state)?
            }
            () = tokio::time::sleep(WAIT) => return Err(auth_error("the login timed out")),
        };
        self.exchange(http, &code, &redirect, &verifier).await
    }

    /// Answers the requests of the browser until the one of the redirect comes.
    async fn redirected(
        &self,
        listener: &TcpListener,
        state: &str,
    ) -> Result<String, ProviderError> {
        loop {
            let (mut socket, _) = listener
                .accept()
                .await
                .map_err(|error| auth_error(format!("the redirect failed: {error}")))?;
            let mut head = Vec::new();
            let mut buffer = [0_u8; 2048];
            while head.len() < 16_384 && !head.windows(4).any(|window| window == b"\r\n\r\n") {
                match socket.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => head.extend_from_slice(&buffer[..read]),
                }
            }
            let head = String::from_utf8_lossy(&head);
            let target = head
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or_default();
            let called = reqwest::Url::parse(&format!("http://{}{target}", self.host)).ok();
            let (status, text, result) = match called.filter(|url| url.path() == self.path) {
                None => ("404 Not Found", "Not found.", None),
                Some(url) => match code_of(url.as_str(), state) {
                    Ok(code) => (
                        "200 OK",
                        "Login complete. You can close this tab and go back to tmrw.",
                        Some(Ok(code)),
                    ),
                    Err(error) => ("400 Bad Request", "Login failed.", Some(Err(error))),
                },
            };
            let page = format!(
                "HTTP/1.1 {status}\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                text.len()
            );
            let _ = socket.write_all(page.as_bytes()).await;
            let _ = socket.shutdown().await;
            if let Some(result) = result {
                return result;
            }
        }
    }

    async fn exchange(
        &self,
        http: &reqwest::Client,
        code: &str,
        redirect: &str,
        verifier: &str,
    ) -> Result<OAuthTokens, ProviderError> {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect),
            ("client_id", self.client_id),
            ("code_verifier", verifier),
        ];
        if let Some(secret) = self.client_secret {
            form.push(("client_secret", secret));
        }
        let body = reqwest::Url::parse_with_params("http://x", form)
            .ok()
            .and_then(|url| url.query().map(str::to_owned))
            .unwrap_or_default();
        let response = http
            .post(&self.token_url)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(crate::anthropic::network_error)?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(crate::anthropic::network_error)?;
        if !status.is_success() {
            // Only the OAuth error code is reported: the body of a token endpoint can echo input.
            let body = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
            let code = body["error"]["code"]
                .as_str()
                .or(body["error"].as_str())
                .unwrap_or_default();
            return Err(ProviderError {
                kind: ErrorKind::Auth,
                message: format!("OAuth token endpoint returned {status} {code}")
                    .trim()
                    .to_owned(),
            });
        }
        #[derive(Deserialize)]
        struct Issued {
            access_token: Secret,
            refresh_token: Option<Secret>,
            expires_in: Option<u64>,
        }
        let issued: Issued = serde_json::from_str(&text)
            .map_err(|_| auth_error("OAuth token endpoint returned an unreadable response"))?;
        Ok(OAuthTokens {
            access: issued.access_token,
            refresh: issued
                .refresh_token
                .ok_or_else(|| auth_error("OAuth token endpoint returned no refresh token"))?,
            expires: now_ms() + issued.expires_in.unwrap_or(3600) * 1000,
        })
    }
}

/// The code of what the redirect or the user gave: the address with `code` and `state`, or the
/// bare code.
fn code_of(given: &str, state: &str) -> Result<String, ProviderError> {
    let given = given.trim();
    let query = given.split_once('?').map_or(given, |(_, query)| query);
    let parsed = reqwest::Url::parse(&format!("http://x/?{query}")).ok();
    let Some(url) = parsed.filter(|_| query.contains("code=")) else {
        return match given.is_empty() {
            true => Err(auth_error("no code was pasted")),
            false => Ok(given.to_owned()),
        };
    };
    let value = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    if let Some(error) = value("error") {
        return Err(auth_error(format!("the login was refused: {error}")));
    }
    if value("state").is_some_and(|seen| seen != state) {
        return Err(auth_error("the redirect does not match this login attempt"));
    }
    value("code").ok_or_else(|| auth_error("the redirect carries no code"))
}

fn random(length: usize) -> Result<String, ProviderError> {
    let mut bytes = vec![0_u8; length];
    getrandom::fill(&mut bytes).map_err(|error| auth_error(format!("no randomness: {error}")))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Signs in to ChatGPT (`openai`) or Google (`gemini`) and saves the login in the entry of
/// `provider` of the auth file `path`.
///
/// # Errors
/// The provider has no native login, the redirect fails, or the code is refused.
pub(crate) async fn login(
    provider: &str,
    path: &std::path::Path,
    paste: impl FnOnce(&str) -> io::Result<String> + Send + 'static,
) -> Result<(), ProviderError> {
    let app = match provider {
        crate::OPENAI => OAuthApp::chatgpt(crate::OpenAiConfig::default().token_url),
        crate::GEMINI => crate::gemini::oauth_app(),
        other => return Err(auth_error(format!("{other} has no native login"))),
    };
    let tokens = app.login(&crate::network::plain(), paste).await?;
    crate::auth::AuthStore::for_provider(path, provider).save_oauth(&tokens)
}

const DEVICE_API: &str = "https://auth.openai.com/api/accounts/deviceauth";
const DEVICE_PAGE: &str = "https://auth.openai.com/codex/device";
const DEVICE_REDIRECT: &str = "https://auth.openai.com/deviceauth/callback";
const DEVICE_WAIT: Duration = Duration::from_secs(900);

/// Signs in to ChatGPT without a browser on this machine: the user types a one-time code on the
/// page `announce` is given, and tmrw polls until it is approved. Saves the login in the `openai`
/// entry of the auth file `path`.
///
/// # Errors
/// The code is refused or expires, or the token endpoint fails.
pub(crate) async fn login_device(
    path: &std::path::Path,
    announce: impl FnOnce(&str, &str),
) -> Result<(), ProviderError> {
    let app = OAuthApp::chatgpt(crate::OpenAiConfig::default().token_url);
    let http = crate::network::plain();
    let post = |url: String, body: serde_json::Value| {
        let http = http.clone();
        async move {
            http.post(url)
                .json(&body)
                .send()
                .await
                .map_err(crate::anthropic::network_error)
        }
    };
    let response = post(
        format!("{DEVICE_API}/usercode"),
        serde_json::json!({ "client_id": app.client_id }),
    )
    .await?;
    if !response.status().is_success() {
        return Err(auth_error(format!(
            "the device login is not available ({})",
            response.status()
        )));
    }
    #[derive(Deserialize)]
    struct Started {
        device_auth_id: String,
        #[serde(alias = "usercode")]
        user_code: String,
        #[serde(default)]
        interval: serde_json::Value,
    }
    let started: Started = response
        .json()
        .await
        .map_err(|_| auth_error("the device login returned an unreadable response"))?;
    let interval = started
        .interval
        .as_u64()
        .or_else(|| {
            started
                .interval
                .as_str()
                .and_then(|text| text.trim().parse().ok())
        })
        .unwrap_or(5)
        .max(1);
    announce(DEVICE_PAGE, &started.user_code);
    #[derive(Deserialize)]
    struct Approved {
        authorization_code: String,
        code_verifier: String,
    }
    let deadline = tokio::time::Instant::now() + DEVICE_WAIT;
    let approved: Approved = loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        if tokio::time::Instant::now() >= deadline {
            return Err(auth_error("the device login timed out"));
        }
        let polled = post(
            format!("{DEVICE_API}/token"),
            serde_json::json!({
                "device_auth_id": started.device_auth_id,
                "user_code": started.user_code,
            }),
        )
        .await?;
        let status = polled.status();
        if status.is_success() {
            break polled
                .json()
                .await
                .map_err(|_| auth_error("the device login returned an unreadable response"))?;
        }
        // Not approved yet: the endpoint answers 403 or 404 until the user has typed the code.
        if !matches!(status.as_u16(), 403 | 404) {
            return Err(auth_error(format!("the device login failed ({status})")));
        }
    };
    let tokens = app
        .exchange(
            &http,
            &approved.authorization_code,
            DEVICE_REDIRECT,
            &approved.code_verifier,
        )
        .await?;
    crate::auth::AuthStore::for_provider(path, crate::OPENAI).save_oauth(&tokens)
}
