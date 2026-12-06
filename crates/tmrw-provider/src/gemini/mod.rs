//! Native Gemini client: `streamGenerateContent` over SSE, with an API key or a Google login
//! (ADR 0016).
//!
//! An API key talks to `generativelanguage.googleapis.com`. A Google login, the one the Gemini
//! CLI keeps in `~/.gemini/oauth_creds.json`, talks to the Code Assist endpoint that the CLI
//! itself uses: same body, wrapped with the model and a project, and every answer wrapped in
//! `response`. That login is **experimental** (decision of 2026-11-29): it borrows the Gemini
//! CLI's OAuth client and an endpoint Google documents for that CLI only. The Gemini CLI keeps
//! the login in `oauth_creds.json` only when it stores credentials in a file: with
//! `GEMINI_FORCE_ENCRYPTED_FILE_STORAGE=true`, or once it moved them to the system keychain
//! (`packages/core/src/code_assist/oauth-credential-storage.ts`), the file is gone or stale and
//! tmrw cannot read the login. Neither `GEMINI_API_KEY` nor `GOOGLE_API_KEY` is read: API billing is an explicit
//! choice, made with `tmrw login --provider gemini --api-key --account NAME`.

mod sse;
pub(crate) mod wire;

use crate::accounts::{Account, AccountPlan, Method};
use crate::anthropic::{describe, in_account, network_error};
use crate::auth::{self, AuthStore, OAuthTokens, StoredCredential, TokenFile};
use crate::openai::form_encode;
use crate::quota::Exhausted;
use crate::secret::Secret;
use crate::shared::Body;
use crate::{
    AccountSwitch, CacheMode, Capabilities, ErrorKind, Provider, ProviderError, Request,
    StreamEvent,
};
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use sse::Decoder;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The body of an API-key request, for the benches and the tests.
#[cfg(any(test, feature = "bench"))]
pub(crate) fn api_key_body(request: &crate::Request) -> Body {
    wire::with_contents(wire::body(request), request)
}

/// Gemini CLI's public installed-app OAuth client: the Google login it stores belongs to it, so
/// only it can renew that login. An installed app's secret is not confidential (Google's own
/// words). Both values are those of `packages/core/src/code_assist/oauth2.ts:76-85` in
/// google-gemini/gemini-cli (checked 2026-11-29), not yet tried against the real token endpoint:
/// a wrong value makes the refresh fail with `invalid_client`, and the error says to sign in
/// again with the Gemini CLI.
const CLIENT_ID: &str = "681255809395-oo8ft2oprdrnp9e3aqf6av3hmdib135j.apps.googleusercontent.com";
const CLIENT_SECRET: &str = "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";
/// The client of the Gemini CLI, which the native Google login runs on.
pub(crate) fn oauth_app() -> crate::loopback::OAuthApp {
    crate::loopback::OAuthApp::google(GeminiConfig::default().token_url, CLIENT_ID, CLIENT_SECRET)
}

/// Refresh only when the access token expires within this long.
const REFRESH_MARGIN_MS: u64 = 60_000;

/// Where the login is looked up. With `accounts`, the named accounts of the registry, the selected
/// one first and the failover order after it. Without, in order: tmrw's own auth file (the
/// `gemini` entry: an opted-in API key), then the Gemini CLI's `oauth_creds.json`.
#[derive(Debug, Clone)]
pub struct GeminiConfig {
    /// `{api_base_url}/models/{model}:streamGenerateContent` serves an API key.
    /// `GEMINI_BASE_URL` overrides it.
    pub api_base_url: String,
    /// `{code_assist_url}/v1internal:streamGenerateContent` serves a Google login.
    pub code_assist_url: String,
    pub token_url: String,
    pub oauth_client_id: String,
    pub oauth_client_secret: String,
    pub tmrw_auth: AuthStore,
    pub gemini_cli_path: PathBuf,
    pub accounts: Option<AccountPlan>,
    /// The Google Cloud project of a Code Assist request: `GOOGLE_CLOUD_PROJECT`. Unset, the
    /// endpoint assigns one (see `Inner::project`). A purely numeric value is refused: it is a
    /// project number, not a project id.
    pub project: Option<String>,
    /// How long to wait between two polls of the `onboardUser` operation. The Gemini CLI
    /// waits 5 s.
    pub onboard_poll: Duration,
    /// How long the `onboardUser` operation may run before the request gives up. The Gemini
    /// CLI never gives up; a request here must not hang on it.
    pub onboard_timeout: Duration,
    /// The way to the machine that holds the refresh token of the delegated accounts; unset,
    /// the holder pushes them ([`crate::Pushed`]).
    pub holder: Option<Arc<dyn crate::TokenHolder>>,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        Self {
            api_base_url: env("GEMINI_BASE_URL").map_or_else(
                || "https://generativelanguage.googleapis.com/v1beta".into(),
                |url| url.trim_end_matches('/').to_string(),
            ),
            code_assist_url: "https://cloudcode-pa.googleapis.com".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            oauth_client_id: CLIENT_ID.into(),
            oauth_client_secret: CLIENT_SECRET.into(),
            tmrw_auth: AuthStore::gemini(AuthStore::default_path()),
            gemini_cli_path: auth::gemini_cli_path(),
            accounts: None,
            project: env("GOOGLE_CLOUD_PROJECT").or_else(|| env("GOOGLE_CLOUD_PROJECT_ID")),
            onboard_poll: Duration::from_secs(5),
            onboard_timeout: Duration::from_secs(120),
            holder: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GeminiProvider {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    config: GeminiConfig,
    http: reqwest::Client,
    /// The index in the account chain that served the last request: the next one starts there.
    active: AtomicUsize,
    /// The Code Assist project of each login, by token file.
    projects: Mutex<HashMap<PathBuf, String>>,
}

enum Credential {
    ApiKey(Secret),
    /// A Google login; `file` is the token file it came from.
    CodeAssist {
        token: Secret,
        file: PathBuf,
    },
}

impl GeminiProvider {
    /// The holder's side of a delegated login of `account`: see `Inner::issue`.
    pub(crate) async fn issue(
        &self,
        account: &Account,
        after: u64,
    ) -> Result<crate::AccessToken, ProviderError> {
        self.inner.issue(account, after).await
    }

    pub fn new() -> Self {
        Self::with_config(GeminiConfig::default())
    }

    pub fn with_config(config: GeminiConfig) -> Self {
        let http = crate::network::client()
            .build()
            .expect("the TLS backend initializes");
        Self {
            inner: Arc::new(Inner {
                config,
                http,
                active: AtomicUsize::new(0),
                projects: Mutex::default(),
            }),
        }
    }
}

impl Default for GeminiProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl Provider for GeminiProvider {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let inner = self.inner.clone();
        stream::once(async move {
            let mut switches = Vec::new();
            let opened = inner.open(&request, &mut switches).await;
            (switches, opened)
        })
        .flat_map(|(switches, opened)| {
            let rest = match opened {
                Ok(response) => crate::stream::decode(response, Decoder::default()).boxed(),
                Err(error) => stream::once(async move { Err(error) }).boxed(),
            };
            crate::with_switches(switches, rest)
        })
        .boxed()
    }

    fn capabilities(&self, model: &str) -> Capabilities {
        let thinks = wire::thinks(model);
        let model = model.to_ascii_lowercase();
        let fourth = model.contains("gemini-4");
        Capabilities {
            // Implicit caching came with the 2.5 models: a repeated prefix is read from the
            // cache with nothing to send.
            cache: match thinks || fourth {
                true => CacheMode::Automatic,
                false => CacheMode::None,
            },
            deferred_tools: false,
            server_tools: false,
            advisor: false,
            effort: thinks,
            thinking: thinks,
            // Every Gemini model is multimodal; the open Gemma models the API also serves are not.
            images: model.starts_with("gemini") || model.contains("/gemini"),
            // A `functionResponse` carries JSON: the adapter writes a tool result as text.
            tool_result_media: false,
            max_context: match model.contains("1.5-pro") {
                true => 2_097_152,
                false => 1_048_576,
            },
            server_compaction: false,
            threshold_compaction: false,
            server_clearing: false,
            system_messages: false,
            // On Gemini 4 a call that adds fewer than 2 050 tokens to the conversation has the last
            // 2 050 tokens of its (reprocessed) final window processed again, at the full price.
            // There is no explicit cache to avoid it, so the cost is reported
            // (`CacheTurn::reprocessed`).
            min_cached_turn: match fourth {
                true => 2_050,
                false => 0,
            },
            // The implicit cache takes a request only from a minimum size, which is not the
            // 2 050 above: 4 096 tokens for the 3.x and 4 models, 2 048 for the 2.5 ones.
            min_cacheable: match (fourth, model.contains("gemini-3"), thinks) {
                (true, _, _) | (_, true, _) => 4_096,
                (_, _, true) => 2_048,
                _ => 0,
            },
            min_output_tokens: 1,
        }
    }
}

/// A failed request: the error to report, and the exhausted quota when the response says so.
struct Failure {
    error: ProviderError,
    exhausted: Option<Exhausted>,
}

fn failed(error: ProviderError) -> Failure {
    Failure {
        error,
        exhausted: None,
    }
}

impl Inner {
    /// Moves to another account are pushed to `switches`.
    async fn open(
        &self,
        request: &Request,
        switches: &mut Vec<AccountSwitch>,
    ) -> Result<reqwest::Response, ProviderError> {
        let Some(plan) = &self.config.accounts else {
            let credential = self.credential().await?;
            return self
                .send(request, &credential)
                .await
                .map_err(|failure| failure.error);
        };
        self.open_with_accounts(request, plan, switches).await
    }

    /// Tries the accounts of the chain from the one that served last. A request moves to the
    /// next account only when the response says the quota of the day (or of the plan) is spent;
    /// any other failure, a per-minute 429 included, is returned as it is.
    async fn open_with_accounts(
        &self,
        request: &Request,
        plan: &AccountPlan,
        switches: &mut Vec<AccountSwitch>,
    ) -> Result<reqwest::Response, ProviderError> {
        let chain = &plan.chain;
        let start = self.active.load(Ordering::Relaxed) % chain.len();
        let mut hits = Vec::new();
        for step in 0..chain.len() {
            let index = (start + step) % chain.len();
            let account = &chain[index];
            let credential = self
                .account_credential(account)
                .await
                .map_err(|error| in_account(account, error))?;
            let failure = match self.send(request, &credential).await {
                Ok(response) => {
                    self.active.store(index, Ordering::Relaxed);
                    return Ok(response);
                }
                Err(failure) => failure,
            };
            let Some(hit) = failure.exhausted else {
                return Err(in_account(account, failure.error));
            };
            let reason = describe(&hit);
            if step + 1 < chain.len() {
                let next = &chain[(index + 1) % chain.len()];
                switches.push(AccountSwitch {
                    provider: account.provider.clone(),
                    from: account.name.clone(),
                    to: next.name.clone(),
                    reason: reason.clone(),
                });
            }
            hits.push(format!("{}: {reason}", account.name));
        }
        Err(ProviderError {
            kind: ErrorKind::QuotaExhausted,
            message: format!("every Gemini account is out of quota ({})", hits.join("; ")),
        })
    }

    async fn account_credential(&self, account: &Account) -> Result<Credential, ProviderError> {
        match account.method {
            Method::ApiKey => match account.auth_store().load()? {
                Some(StoredCredential::ApiKey(key)) => Ok(Credential::ApiKey(key)),
                _ => Err(auth::auth_error(format!(
                    "the API key is gone: run `tmrw login --provider gemini --account {} --api-key`",
                    account.name
                ))),
            },
            Method::Oauth if account.delegation().is_some() => {
                let holder = self.config.holder.as_deref().unwrap_or(&crate::Pushed);
                let token = crate::delegation::delegated_access(holder, account, None).await?;
                Ok(Credential::CodeAssist {
                    token,
                    file: account.path.clone(),
                })
            }
            Method::Oauth => {
                let file = account.token_file();
                let tokens = file.read()?.ok_or_else(|| {
                    auth::auth_error(format!(
                        "no Google login in {}: sign in again with the Gemini CLI (it only writes that file when it does not use the system keychain nor GEMINI_FORCE_ENCRYPTED_FILE_STORAGE=true), or import another store",
                        account.path.display()
                    ))
                })?;
                self.fresh_access(&file, tokens).await
            }
        }
    }

    async fn credential(&self) -> Result<Credential, ProviderError> {
        let config = &self.config;
        match config.tmrw_auth.load()? {
            Some(StoredCredential::ApiKey(key)) => return Ok(Credential::ApiKey(key)),
            Some(StoredCredential::OAuth(tokens)) => {
                return self.fresh_access(config.tmrw_auth.file(), tokens).await;
            }
            None => {}
        }
        // A foreign file that cannot be read or parsed is skipped, not fatal.
        let file = TokenFile::gemini_cli(&config.gemini_cli_path);
        if let Ok(Some(tokens)) = file.read() {
            return self.fresh_access(&file, tokens).await;
        }
        Err(auth::auth_error(
            "no Gemini login found (checked tmrw's auth.json and ~/.gemini/oauth_creds.json): add an API key with `tmrw login --provider gemini --api-key --account NAME`, or sign in with the Gemini CLI, then run `tmrw auth import --source gemini-cli` (experimental; the Gemini CLI does not write ~/.gemini/oauth_creds.json when GEMINI_FORCE_ENCRYPTED_FILE_STORAGE=true or when it uses the system keychain)",
        ))
    }

    /// Refreshes only a token that expires within the margin. The exchange runs under the file
    /// lock, after re-reading the file, and its result goes back to the file the login came
    /// from: the Gemini CLI reads it too.
    async fn fresh_access(
        &self,
        file: &TokenFile,
        tokens: OAuthTokens,
    ) -> Result<Credential, ProviderError> {
        let tokens = self.fresh_tokens(file, tokens, 0).await?;
        Ok(Credential::CodeAssist {
            token: tokens.access,
            file: file.path().to_path_buf(),
        })
    }

    async fn fresh_tokens(
        &self,
        file: &TokenFile,
        tokens: OAuthTokens,
        after: u64,
    ) -> Result<OAuthTokens, ProviderError> {
        if tokens.expires > (auth::now_ms() + REFRESH_MARGIN_MS).max(after) {
            return Ok(tokens);
        }
        let _lock = file.lock().await?;
        let current = file
            .read()?
            .ok_or_else(|| auth::auth_error("the Google login disappeared"))?;
        if current.expires > (auth::now_ms() + REFRESH_MARGIN_MS).max(after) {
            return Ok(current);
        }
        let renewed = self.refresh(&current).await?;
        file.write(&renewed)?;
        Ok(renewed)
    }

    /// The holder's side of a delegated Google login: its access token, renewed here when it
    /// nears its expiry. Never the refresh token.
    pub(crate) async fn issue(
        &self,
        account: &Account,
        after: u64,
    ) -> Result<crate::AccessToken, ProviderError> {
        let file = account.token_file();
        let tokens = file
            .read()?
            .ok_or_else(|| auth::auth_error(format!("account '{}' has no login", account.name)))?;
        let tokens = self.fresh_tokens(&file, tokens, after).await?;
        Ok(crate::AccessToken {
            access: tokens.access,
            expires: tokens.expires,
            account_id: None,
        })
    }

    /// The OAuth refresh: a form-encoded POST. Google answers with a new access token and, as a
    /// rule, no new refresh token.
    async fn refresh(&self, tokens: &OAuthTokens) -> Result<OAuthTokens, ProviderError> {
        let config = &self.config;
        let body = [
            ("grant_type", "refresh_token"),
            ("refresh_token", tokens.refresh.expose()),
            ("client_id", config.oauth_client_id.as_str()),
            ("client_secret", config.oauth_client_secret.as_str()),
        ]
        .map(|(name, value)| format!("{name}={}", form_encode(value)))
        .join("&");
        let response = self
            .http
            .post(&config.token_url)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("user-agent", user_agent())
            .body(body)
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status();
        let text = response.text().await.map_err(network_error)?;
        if !status.is_success() {
            // Only the OAuth error code is reported: the body of a token endpoint can echo input.
            let body = serde_json::from_str::<Value>(&text).unwrap_or_default();
            let code = body["error"].as_str().unwrap_or_default();
            return Err(ProviderError {
                kind: if status.as_u16() == 429 {
                    ErrorKind::RateLimited
                } else {
                    ErrorKind::Auth
                },
                message: format!(
                    "OAuth token endpoint returned {status} {code}; sign in again with the Gemini CLI"
                )
                .replace("  ", " "),
            });
        }
        #[derive(serde::Deserialize)]
        struct Renewed {
            access_token: Secret,
            refresh_token: Option<Secret>,
            expires_in: Option<u64>,
        }
        let renewed: Renewed = serde_json::from_str(&text).map_err(|_| {
            auth::auth_error("OAuth token endpoint returned an unreadable response")
        })?;
        Ok(OAuthTokens {
            refresh: renewed
                .refresh_token
                .unwrap_or_else(|| tokens.refresh.clone()),
            expires: auth::now_ms() + renewed.expires_in.unwrap_or(3600) * 1000,
            access: renewed.access_token,
        })
    }

    async fn send(
        &self,
        request: &Request,
        credential: &Credential,
    ) -> Result<reqwest::Response, Failure> {
        let config = &self.config;
        let model = request
            .model
            .strip_prefix("models/")
            .unwrap_or(&request.model);
        let body = wire::body(request);
        let (url, body) = match credential {
            Credential::ApiKey(_) => (
                format!(
                    "{}/models/{model}:streamGenerateContent?alt=sse",
                    config.api_base_url
                ),
                wire::with_contents(body, request),
            ),
            Credential::CodeAssist { token, file } => {
                let project = self.project(token, file).await.map_err(failed)?;
                (
                    format!(
                        "{}/v1internal:streamGenerateContent?alt=sse",
                        config.code_assist_url
                    ),
                    Body::within(
                        json!({
                            "model": model,
                            "project": project,
                            "user_prompt_id": random_hex(16),
                        }),
                        "request",
                        body,
                        "contents",
                        |body| wire::contents(request, body),
                    ),
                )
            }
        };
        let response = body
            .attach(self.http.post(url).headers(headers(credential)))
            .send()
            .await
            .map_err(|error| failed(network_error(error)))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let text = response
            .text()
            .await
            .map_err(|error| failed(network_error(error)))?;
        // The error comes as an object, or as the one element of an array.
        let body = serde_json::from_str::<Value>(&text).unwrap_or_default();
        let error = match body.get(0).unwrap_or(&body)["error"].is_object() {
            true => api_error(&body.get(0).unwrap_or(&body)["error"]),
            false => ApiError {
                message: text.chars().take(300).collect(),
                ..ApiError::default()
            },
        };
        let exhausted = error.exhausted(status.as_u16());
        let mut mapped = map_api_error(Some(status.as_u16()), &error);
        if exhausted.is_some() {
            mapped.kind = ErrorKind::QuotaExhausted;
        }
        Err(Failure {
            error: mapped,
            exhausted,
        })
    }

    /// The project Code Assist bills the request to, and the setup of the login that goes with
    /// it, as the Gemini CLI does it (`packages/core/src/code_assist/setup.ts`, `_doSetupUser`):
    /// `loadCodeAssist` says whether the login is onboarded; if not, `onboardUser` enrols it in
    /// the default tier of `allowedTiers`, and its long-running operation is polled until done.
    /// The project is kept for the next requests of the same login.
    async fn project(&self, token: &Secret, file: &PathBuf) -> Result<String, ProviderError> {
        let configured = self.config.project.as_deref();
        if let Some(project) = configured
            && !project.is_empty()
            && project.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(auth::auth_error(format!(
                "Invalid Google Cloud Project ID: \"{project}\". GOOGLE_CLOUD_PROJECT (or GOOGLE_CLOUD_PROJECT_ID) must be your string-based Project ID (e.g. \"my-project-123\"), not your numeric Project Number"
            )));
        }
        if let Some(project) = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(file)
        {
            return Ok(project.clone());
        }
        let credential = Credential::CodeAssist {
            token: token.clone(),
            file: file.clone(),
        };
        let metadata = json!({
            "ideType": "IDE_UNSPECIFIED",
            "platform": "PLATFORM_UNSPECIFIED",
            "pluginType": "GEMINI",
        });
        let loaded = self
            .code_assist(
                &credential,
                "loadCodeAssist",
                with_project(json!({ "metadata": metadata }), configured),
            )
            .await?;
        let project = match loaded["currentTier"].is_object() {
            true => project_id(&loaded["cloudaicompanionProject"])
                .or(configured)
                .map(str::to_owned),
            false => {
                let onboard = onboard_request(&loaded, &metadata, configured);
                let operation = self
                    .code_assist(&credential, "onboardUser", onboard)
                    .await?;
                let finished = self.await_operation(&credential, operation).await?;
                project_id(&finished["response"]["cloudaicompanionProject"])
                    .or(configured)
                    .map(str::to_owned)
            }
        };
        let project = project.ok_or_else(|| no_project(&loaded))?;
        self.projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(file.clone(), project.clone());
        Ok(project)
    }

    /// One Code Assist method: a POST of `body` to `{code_assist_url}/v1internal:{method}`.
    async fn code_assist(
        &self,
        credential: &Credential,
        method: &str,
        body: Value,
    ) -> Result<Value, ProviderError> {
        let request = self
            .http
            .post(format!(
                "{}/v1internal:{method}",
                self.config.code_assist_url
            ))
            .headers(headers(credential))
            .body(body.to_string());
        decode_code_assist(request).await
    }

    /// Polls a long-running operation (`GET /v1internal/{name}`) until it is done, as the Gemini
    /// CLI does every 5 s, but for a bounded time.
    async fn await_operation(
        &self,
        credential: &Credential,
        mut operation: Value,
    ) -> Result<Value, ProviderError> {
        let config = &self.config;
        let deadline = tokio::time::Instant::now() + config.onboard_timeout;
        while operation["done"] != true {
            // No name to poll: nothing more will come of this operation.
            let Some(name) = operation["name"].as_str() else {
                break;
            };
            if tokio::time::Instant::now() + config.onboard_poll > deadline {
                return Err(ProviderError {
                    kind: ErrorKind::Network,
                    message: format!(
                        "the Code Assist onboarding did not finish within {} s: try again in a minute, or run `gemini` once to finish its setup",
                        config.onboard_timeout.as_secs()
                    ),
                });
            }
            tokio::time::sleep(config.onboard_poll).await;
            let request = self
                .http
                .get(format!("{}/v1internal/{name}", config.code_assist_url))
                .headers(headers(credential));
            operation = decode_code_assist(request).await?;
        }
        Ok(operation)
    }
}

async fn decode_code_assist(request: reqwest::RequestBuilder) -> Result<Value, ProviderError> {
    let response = request.send().await.map_err(network_error)?;
    let status = response.status();
    let body: Value = serde_json::from_str(&response.text().await.map_err(network_error)?)
        .map_err(|_| auth::auth_error("Code Assist returned an unreadable response"))?;
    if !status.is_success() {
        return Err(map_api_error(
            Some(status.as_u16()),
            &api_error(&body["error"]),
        ));
    }
    Ok(body)
}

/// The project of a response: a string, or an object holding the project `id`.
fn project_id(field: &Value) -> Option<&str> {
    field
        .as_str()
        .or_else(|| field["id"].as_str())
        .filter(|project| !project.is_empty())
}

/// The `onboardUser` request of a login that is not onboarded yet: the tier that `allowedTiers`
/// marks as default, else the legacy tier. The free tier runs on a project Google manages, and a
/// project in its request is refused (`Precondition Failed`).
fn onboard_request(loaded: &Value, metadata: &Value, configured: Option<&str>) -> Value {
    let tier = loaded["allowedTiers"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|tier| tier["isDefault"] == true)
        .and_then(|tier| tier["id"].as_str())
        .unwrap_or("legacy-tier");
    match tier {
        "free-tier" => json!({ "tierId": tier, "metadata": metadata }),
        _ => with_project(json!({ "tierId": tier, "metadata": metadata }), configured),
    }
}

/// Names the configured project in a request body, where the Gemini CLI puts it.
fn with_project(mut body: Value, configured: Option<&str>) -> Value {
    if let Some(project) = configured {
        body["cloudaicompanionProject"] = project.into();
        body["metadata"]["duetProject"] = project.into();
    }
    body
}

/// The login has no project: the endpoint says why it is not eligible, else a project must be
/// configured.
fn no_project(loaded: &Value) -> ProviderError {
    let reasons: Vec<&str> = loaded["ineligibleTiers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tier| tier["reasonMessage"].as_str())
        .collect();
    match reasons.is_empty() {
        true => auth::auth_error(
            "this Google login has no Code Assist project: set GOOGLE_CLOUD_PROJECT (or GOOGLE_CLOUD_PROJECT_ID) to your string Project ID, or run `gemini` once to finish its setup",
        ),
        false => auth::auth_error(format!(
            "this Google login is not eligible for Code Assist: {}",
            reasons.join(", ")
        )),
    }
}

fn user_agent() -> String {
    format!("tmrw/{}", env!("CARGO_PKG_VERSION"))
}

pub(crate) fn random_hex(bytes: usize) -> String {
    let mut random = vec![0u8; bytes];
    // A failure leaves zeros: the id then only repeats.
    let _ = getrandom::fill(&mut random);
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn headers(credential: &Credential) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut set = |name: &'static str, value: &str, sensitive: bool| {
        // A value that is not valid is sent empty and the API answers 401 instead of this
        // client panicking.
        let mut value = HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static(""));
        value.set_sensitive(sensitive);
        headers.insert(HeaderName::from_static(name), value);
    };
    set("content-type", "application/json", false);
    set("accept", "text/event-stream", false);
    set("user-agent", &user_agent(), false);
    match credential {
        Credential::ApiKey(key) => set("x-goog-api-key", key.expose(), true),
        Credential::CodeAssist { token, .. } => {
            set("authorization", &format!("Bearer {}", token.expose()), true);
        }
    }
    headers
}

/// What Google reports about a failure: the `error` object of an HTTP body or of a stream event.
#[derive(Debug, Default)]
pub(crate) struct ApiError {
    /// `RESOURCE_EXHAUSTED`, `UNAVAILABLE`, `INVALID_ARGUMENT`...
    status: String,
    message: String,
    /// The `reason` of an `ErrorInfo` detail: `API_KEY_INVALID`.
    reason: String,
    /// A quota that does not clear within the minute: per day (`PerDay`, `Daily`), a limit of
    /// zero, `QUOTA_EXHAUSTED`, or a reset that the message or a long `retryDelay` puts far off.
    spent: Option<String>,
    /// Seconds until the quota opens again, from the message or from `RetryInfo`.
    reset_after: Option<u64>,
}

/// A `RATE_LIMIT_EXCEEDED` that asks for more than this is a spent quota in all but name
/// (`googleQuotaErrors.ts` of the Gemini CLI: `MAX_RETRYABLE_DELAY_SECONDS`).
const MAX_RETRYABLE_DELAY: u64 = 300;

/// Classifies a Google error the way the Gemini CLI does (`utils/googleQuotaErrors.ts`): a quota id
/// that holds `PerDay` or `Daily` is the quota of the day; an `ErrorInfo` reason of
/// `QUOTA_EXHAUSTED` is a quota spent; `RATE_LIMIT_EXCEEDED` is a rate limit that clears by
/// itself, unless it asks to wait longer than [`MAX_RETRYABLE_DELAY`].
pub(crate) fn api_error(error: &Value) -> ApiError {
    let message = error["message"].as_str().unwrap_or_default().to_owned();
    let details: Vec<&Value> = error["details"].as_array().into_iter().flatten().collect();
    let reason = details
        .iter()
        .find_map(|detail| detail["reason"].as_str())
        .unwrap_or_default()
        .to_owned();
    let violation = details
        .iter()
        .flat_map(|detail| detail["violations"].as_array().into_iter().flatten())
        .find(|violation| {
            violation["quotaId"]
                .as_str()
                .is_some_and(|id| id.contains("PerDay") || id.contains("Daily"))
                || violation["quotaValue"].as_str() == Some("0")
        });
    let message_reset = message
        .split_once("reset after ")
        .and_then(|(_, rest)| parse_duration(rest.split_whitespace().next()?));
    let retry_delay = details
        .iter()
        .find_map(|detail| detail["retryDelay"].as_str())
        .and_then(parse_duration);
    let reset_after = message_reset.or(retry_delay);
    let rate_limited = reason == "RATE_LIMIT_EXCEEDED";
    let spent = violation
        .map(|violation| match violation["quotaId"].as_str() {
            Some(id) if id.contains("PerDay") || id.contains("Daily") => "daily".to_owned(),
            _ => "quota".to_owned(),
        })
        .or_else(|| (reason == "QUOTA_EXHAUSTED").then(|| "quota".to_owned()))
        .or_else(|| {
            // A reset the message announces is a spent quota; so is a rate limit that asks to
            // wait longer than the margin. A plain `retryDelay` is a per-minute limit.
            let long = match rate_limited {
                true => reset_after.is_some_and(|seconds| seconds > MAX_RETRYABLE_DELAY),
                false => message_reset.is_some(),
            };
            long.then(|| "quota".to_owned())
        });
    ApiError {
        status: error["status"].as_str().unwrap_or_default().to_owned(),
        reason,
        spent,
        reset_after,
        message,
    }
}

impl ApiError {
    /// A 429 that says the quota is spent for more than a minute, which only another account
    /// can serve. A per-minute limit is transient and never matches.
    fn exhausted(&self, status: u16) -> Option<Exhausted> {
        let window = self.spent.as_ref()?;
        (status == 429 || self.status == "RESOURCE_EXHAUSTED").then(|| Exhausted {
            window: window.clone(),
            reset: self
                .reset_after
                .map(|seconds| auth::now_ms() / 1000 + seconds),
        })
    }
}

/// `3h12m56s`, `37s`, `1.5s`, in seconds, rounded up.
fn parse_duration(text: &str) -> Option<u64> {
    let mut total = 0.0;
    let mut number = String::new();
    for ch in text.trim_end_matches(['.', ',']).chars() {
        match ch {
            '0'..='9' | '.' => number.push(ch),
            'h' | 'm' | 's' => {
                let value: f64 = number.parse().ok()?;
                total += value
                    * match ch {
                        'h' => 3600.0,
                        'm' => 60.0,
                        _ => 1.0,
                    };
                number.clear();
            }
            _ => return None,
        }
    }
    (number.is_empty() && total > 0.0).then_some(total.ceil() as u64)
}

pub(crate) fn map_api_error(status: Option<u16>, error: &ApiError) -> ProviderError {
    let kind = match (status, error.status.as_str()) {
        _ if error.spent.is_some()
            && (status == Some(429) || error.status == "RESOURCE_EXHAUSTED") =>
        {
            ErrorKind::QuotaExhausted
        }
        (Some(401 | 403), _) | (_, "UNAUTHENTICATED" | "PERMISSION_DENIED") => ErrorKind::Auth,
        _ if error.reason == "API_KEY_INVALID" || error.reason == "API_KEY_EXPIRED" => {
            ErrorKind::Auth
        }
        (Some(429), _) | (_, "RESOURCE_EXHAUSTED") => ErrorKind::RateLimited,
        (Some(503), _) | (_, "UNAVAILABLE") => ErrorKind::Overloaded,
        (Some(400..=499), _) | (_, "INVALID_ARGUMENT" | "NOT_FOUND" | "FAILED_PRECONDITION") => {
            ErrorKind::InvalidRequest
        }
        _ => ErrorKind::Server,
    };
    let message = match (error.message.is_empty(), error.status.is_empty()) {
        (false, _) => error.message.clone(),
        (true, false) => error.status.clone(),
        (true, true) => "unknown error".into(),
    };
    ProviderError {
        kind,
        message: match status {
            Some(status) => format!("HTTP {status}: {message}"),
            None => message,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_read_in_every_form_google_uses() {
        assert_eq!(parse_duration("3h12m56s"), Some(11_576));
        assert_eq!(parse_duration("37s"), Some(37));
        assert_eq!(parse_duration("1.5s"), Some(2));
        assert_eq!(parse_duration("18m."), Some(1_080));
        assert_eq!(parse_duration("soon"), None);
    }
}
