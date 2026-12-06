//! Credentials: the OAuth login of the Claude subscription, its 0600 token file, and the API keys
//! read from the fork's `auth.json` or the environment (ADR 0004).

use crate::secret::Secret;
use crate::{ErrorKind, ProviderError};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fs4::{FileExt, TryLockError};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Public client id of Claude Code's OAuth application, as used by the reference plugin.
const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// The scopes Claude Code's own subscription login holds, minus `org:create_api_key`: tmrw never
/// mints API keys.
const SCOPES: &str = "user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload user:plugins";
/// Entry of both `auth.json` files that holds the Anthropic credential.
const PROVIDER_KEY: &str = "anthropic";
/// Entry of the fork's `auth.json` that holds the ChatGPT or API credential.
pub(crate) const OPENAI_KEY: &str = "openai";
/// Entry of tmrw's `auth.json` that holds a Gemini API key.
pub(crate) const GEMINI_KEY: &str = "gemini";
/// Key of Claude Code's `~/.claude/.credentials.json` that holds the subscription login.
const CLAUDE_CODE_KEY: &str = "claudeAiOauth";
/// Default lifetime when the token endpoint omits `expires_in`.
const DEFAULT_LIFETIME_SECS: u64 = 3600;
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);
/// Refresh only when the access token expires within this long.
pub(crate) const REFRESH_MARGIN_MS: u64 = 60_000;

#[derive(Debug, Clone)]
pub struct OAuthEndpoints {
    pub authorize_url: String,
    pub token_url: String,
    pub redirect_uri: String,
}

impl Default for OAuthEndpoints {
    fn default() -> Self {
        Self {
            authorize_url: "https://claude.ai/oauth/authorize".into(),
            token_url: "https://claude.ai/v1/oauth/token".into(),
            redirect_uri: "https://platform.claude.com/oauth/code/callback".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthTokens {
    pub access: Secret,
    pub refresh: Secret,
    /// Unix time in milliseconds, the same unit as the fork's and Claude Code's files.
    pub expires: u64,
}

/// What tmrw's own auth file holds: one `anthropic` entry, either the subscription login or an
/// API key the user opted into with `tmrw login --api-key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoredCredential {
    OAuth(OAuthTokens),
    ApiKey(Secret),
}

#[derive(Debug, Clone, Copy)]
enum Layout {
    /// `{"<provider>": {"type": "oauth", "access", "refresh", "expires"}}`, tmrw's and the fork's.
    Entry(&'static str),
    /// `{"claudeAiOauth": {"accessToken", "refreshToken", "expiresAt"}}`, Claude Code's.
    ClaudeCode,
    /// Codex CLI's `{"auth_mode": "chatgpt", "tokens": {"access_token", "refresh_token",
    /// "id_token", "account_id"}, "last_refresh"}`. It has no expiry field: the access token is a
    /// JWT, and its `exp` claim is the expiry.
    Codex,
    /// Gemini CLI's `{"access_token", "refresh_token", "expiry_date", ...}`, at the top level of
    /// the file; `expiry_date` is in milliseconds.
    GeminiCli,
}

impl Layout {
    /// The key of the object that holds the login; empty when it is the file itself.
    fn object(self) -> &'static str {
        match self {
            Self::Entry(key) => key,
            Self::ClaudeCode => CLAUDE_CODE_KEY,
            Self::Codex => "tokens",
            Self::GeminiCli => "",
        }
    }

    fn entry(self, root: &Value) -> &Value {
        match self {
            Self::GeminiCli => root,
            _ => &root[self.object()],
        }
    }

    fn entry_mut(self, root: &mut Value) -> &mut Value {
        match self {
            Self::GeminiCli => root,
            _ => &mut root[self.object()],
        }
    }

    /// Names of the access token, refresh token and expiry fields.
    fn fields(self) -> [&'static str; 3] {
        match self {
            Self::Entry(_) => ["access", "refresh", "expires"],
            Self::ClaudeCode => ["accessToken", "refreshToken", "expiresAt"],
            Self::Codex => ["access_token", "refresh_token", ""],
            Self::GeminiCli => ["access_token", "refresh_token", "expiry_date"],
        }
    }
}

/// The claims of a JWT payload. The signature is not checked: the token is only read for its
/// expiry and the plan, never trusted.
pub(crate) fn jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// An OAuth login stored in one of the three files. Refreshed tokens go back to the file they
/// were read from, because the refresh token is shared with the fork or Claude Code.
#[derive(Debug, Clone)]
pub(crate) struct TokenFile {
    path: PathBuf,
    layout: Layout,
}

impl TokenFile {
    /// An entry-layout file with the Anthropic entry: the fork's `auth.json` or one of tmrw's own.
    pub(crate) fn fork(path: &Path) -> Self {
        Self::entry(path, PROVIDER_KEY)
    }

    /// An entry-layout file with the entry `key`.
    pub(crate) fn entry(path: &Path, key: &'static str) -> Self {
        Self {
            path: path.into(),
            layout: Layout::Entry(key),
        }
    }

    /// Codex CLI's `~/.codex/auth.json`.
    pub(crate) fn codex(path: &Path) -> Self {
        Self {
            path: path.into(),
            layout: Layout::Codex,
        }
    }

    /// Gemini CLI's `~/.gemini/oauth_creds.json`.
    pub(crate) fn gemini_cli(path: &Path) -> Self {
        Self {
            path: path.into(),
            layout: Layout::GeminiCli,
        }
    }

    pub(crate) fn claude_code(path: &Path) -> Self {
        Self {
            path: path.into(),
            layout: Layout::ClaudeCode,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// `None` when the file, the entry or one of its fields is missing, or the entry is not an
    /// OAuth login.
    pub(crate) fn read(&self) -> Result<Option<OAuthTokens>, ProviderError> {
        let Some(root) = read_json(&self.path)? else {
            return Ok(None);
        };
        let entry = self.layout.entry(&root);
        if matches!(self.layout, Layout::Entry(_)) && entry["type"] != "oauth" {
            return Ok(None);
        }
        let [access, refresh, expires] = self.layout.fields();
        let text = |name: &str| entry[name].as_str().filter(|value| !value.is_empty());
        let (Some(access), Some(refresh)) = (text(access), text(refresh)) else {
            return Ok(None);
        };
        let expires = match self.layout {
            Layout::Codex => jwt_claims(access)
                .and_then(|claims| claims["exp"].as_u64())
                .map_or(0, |seconds| seconds * 1000),
            _ => match millis(&entry[expires]) {
                Some(expires) => expires,
                None => return Ok(None),
            },
        };
        Ok(Some(OAuthTokens {
            access: Secret::new(access),
            refresh: Secret::new(refresh),
            expires,
        }))
    }

    /// Updates the three token fields in place: every other field and entry of the file is kept,
    /// and so is its mode. The file is replaced atomically.
    pub(crate) fn write(&self, tokens: &OAuthTokens) -> Result<(), ProviderError> {
        self.write_with_id(tokens, None)
    }

    /// [`Self::write`], also replacing the `id_token` of a Codex file, which a refresh renews and
    /// Codex reads for the plan. Codex's `last_refresh` is stamped too.
    pub(crate) fn write_with_id(
        &self,
        tokens: &OAuthTokens,
        id_token: Option<&Secret>,
    ) -> Result<(), ProviderError> {
        let mut root = read_json(&self.path)?
            .ok_or_else(|| auth_error(format!("{} disappeared", self.path.display())))?;
        let entry = self
            .layout
            .entry_mut(&mut root)
            .as_object_mut()
            .ok_or_else(|| auth_error(format!("{} lost its login", self.path.display())))?;
        let [access, refresh, expires] = self.layout.fields();
        entry.insert(access.into(), json!(tokens.access));
        entry.insert(refresh.into(), json!(tokens.refresh));
        if matches!(self.layout, Layout::Codex) {
            if let Some(id_token) = id_token {
                entry.insert("id_token".into(), json!(id_token));
            }
            root["last_refresh"] = json!(rfc3339(now_ms() / 1000));
        } else {
            entry.insert(expires.into(), json!(tokens.expires));
        }
        let mode = std::fs::metadata(&self.path)
            .map_or(0o600, |metadata| metadata.permissions().mode() & 0o777);
        write_atomic(&self.path, &root, mode)
    }

    /// Takes the inter-process lock that serializes refreshes of this file. It is a separate
    /// `<file>.lock` because the file itself is replaced by rename. Callers re-read the tokens
    /// once they hold it: another process may have refreshed in the meantime.
    pub(crate) async fn lock(&self) -> Result<FileLock, ProviderError> {
        lock_beside(&self.path).await
    }

    /// The non-secret subscription fields Claude Code keeps next to its tokens, when they are
    /// there: `subscriptionType` and `rateLimitTier`.
    pub(crate) fn subscription(&self) -> Option<String> {
        let root = read_json(&self.path).ok()??;
        let entry = self.layout.entry(&root);
        let text = |name: &str| entry[name].as_str().filter(|value| !value.is_empty());
        if matches!(self.layout, Layout::Codex | Layout::Entry(OPENAI_KEY)) {
            // The plan is in the JWT claims: `chatgpt (plus)`.
            let claims = jwt_claims(text(self.layout.fields()[0])?)?;
            let plan = claims["https://api.openai.com/auth"]["chatgpt_plan_type"].as_str()?;
            return Some(format!("chatgpt ({plan})"));
        }
        match (text("subscriptionType"), text("rateLimitTier")) {
            (Some(kind), Some(tier)) => Some(format!("{kind} ({tier})")),
            (Some(value), None) | (None, Some(value)) => Some(value.to_owned()),
            (None, None) => None,
        }
    }
}

impl TokenFile {
    /// The ChatGPT account the login belongs to, sent as `chatgpt-account-id`.
    pub(crate) fn account_id(&self) -> Option<String> {
        let root = read_json(&self.path).ok()??;
        let entry = self.layout.entry(&root);
        let stored = ["account_id", "accountId"]
            .iter()
            .find_map(|name| entry[*name].as_str().filter(|id| !id.is_empty()));
        let claim = |token: &str| {
            jwt_claims(entry[token].as_str()?)?["https://api.openai.com/auth"]["chatgpt_account_id"]
                .as_str()
                .map(str::to_owned)
        };
        stored
            .map(str::to_owned)
            .or_else(|| claim("id_token"))
            .or_else(|| claim(self.layout.fields()[0]))
    }
}

/// `2026-11-28T10:00:00Z` for Unix seconds, the format of Codex's `last_refresh`.
fn rfc3339(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Takes the `<path>.lock` inter-process lock, waiting up to [`LOCK_TIMEOUT`].
pub(crate) async fn lock_beside(path: &Path) -> Result<FileLock, ProviderError> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".lock");
    let path = path.with_file_name(name);
    let fail = |error: io::Error| auth_error(format!("cannot lock {}: {error}", path.display()));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(fail)?;
    let deadline = Instant::now() + LOCK_TIMEOUT;
    loop {
        // Polling keeps the task off a blocking `flock`.
        match FileExt::try_lock(&file) {
            Ok(()) => return Ok(FileLock { _file: file }),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => return Err(fail(error.into())),
        }
    }
}

/// The lock is released when the file is closed.
pub(crate) struct FileLock {
    _file: File,
}

/// Tmrw's own auth file, `$XDG_DATA_HOME/tmrw/auth.json`, always 0600.
#[derive(Debug, Clone)]
pub struct AuthStore {
    file: TokenFile,
    /// The entry of the file this store owns: `anthropic` or `openai`.
    key: &'static str,
}

impl AuthStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::for_entry(path, PROVIDER_KEY)
    }

    /// The store of the `openai` entry: an API key, or a ChatGPT login.
    pub fn openai(path: impl Into<PathBuf>) -> Self {
        Self::for_entry(path, OPENAI_KEY)
    }

    /// The store of the `gemini` entry: an API key.
    pub fn gemini(path: impl Into<PathBuf>) -> Self {
        Self::for_entry(path, GEMINI_KEY)
    }

    /// The store of the entry of `provider`.
    pub fn for_provider(path: impl Into<PathBuf>, provider: &str) -> Self {
        match provider {
            crate::OPENAI => Self::openai(path),
            crate::GEMINI => Self::gemini(path),
            _ => Self::new(path),
        }
    }

    fn for_entry(path: impl Into<PathBuf>, key: &'static str) -> Self {
        Self {
            file: TokenFile {
                path: path.into(),
                layout: Layout::Entry(key),
            },
            key,
        }
    }

    /// `$XDG_DATA_HOME/tmrw/auth.json`, or `~/.local/share/tmrw/auth.json`.
    pub fn default_path() -> PathBuf {
        data_dir().join("tmrw").join("auth.json")
    }

    pub fn path(&self) -> &Path {
        &self.file.path
    }

    pub(crate) fn file(&self) -> &TokenFile {
        &self.file
    }

    pub fn load(&self) -> Result<Option<StoredCredential>, ProviderError> {
        let Some(root) = read_json(self.path())? else {
            return Ok(None);
        };
        let entry = &root[self.key];
        if entry["type"] == "api" {
            return Ok(entry["key"]
                .as_str()
                .filter(|key| !key.is_empty())
                .map(|key| StoredCredential::ApiKey(Secret::new(key))));
        }
        Ok(self.file.read()?.map(StoredCredential::OAuth))
    }

    /// Replaces the `anthropic` entry, an API key included.
    pub fn save_oauth(&self, tokens: &OAuthTokens) -> Result<(), ProviderError> {
        self.replace_entry(json!({
            "type": "oauth",
            "access": tokens.access,
            "refresh": tokens.refresh,
            "expires": tokens.expires,
        }))
    }

    /// Replaces the `anthropic` entry, a subscription login included.
    pub fn save_api_key(&self, key: &Secret) -> Result<(), ProviderError> {
        if key.expose().is_empty() {
            return Err(auth_error("the API key is empty"));
        }
        self.replace_entry(json!({ "type": "api", "key": key }))
    }

    /// Drops the `anthropic` entry, and the file when nothing else is left in it.
    pub fn remove(&self) -> Result<(), ProviderError> {
        let Some(Value::Object(mut root)) = read_json(self.path())? else {
            return Ok(());
        };
        root.remove(self.key);
        if root.is_empty() {
            return std::fs::remove_file(self.path()).map_err(|error| {
                auth_error(format!("cannot remove {}: {error}", self.path().display()))
            });
        }
        write_atomic(self.path(), &Value::Object(root), 0o600)
    }

    /// Keeps the other entries of the file.
    fn replace_entry(&self, entry: Value) -> Result<(), ProviderError> {
        let mut root = match read_json(self.path())? {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        root.insert(self.key.into(), entry);
        write_atomic(self.path(), &Value::Object(root), 0o600)
    }
}

/// Path of the fork's `auth.json`: `$XDG_DATA_HOME/opencode/auth.json`.
pub fn fork_auth_path() -> PathBuf {
    data_dir().join("opencode").join("auth.json")
}

/// Path of Codex CLI's `~/.codex/auth.json`: `$CODEX_HOME`, else `~/.codex`.
pub fn codex_auth_path() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(|| home_dir().join(".codex"), PathBuf::from)
        .join("auth.json")
}

/// Path of Gemini CLI's `~/.gemini/oauth_creds.json`: under `$GEMINI_CLI_HOME`, else the home.
pub fn gemini_cli_path() -> PathBuf {
    std::env::var_os("GEMINI_CLI_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(home_dir, PathBuf::from)
        .join(".gemini")
        .join("oauth_creds.json")
}

/// Path of Claude Code's `~/.claude/.credentials.json`.
pub fn claude_credentials_path() -> PathBuf {
    home_dir().join(".claude").join(".credentials.json")
}

/// Runs the PKCE flow: `prompt` receives the authorization URL and returns the code the user
/// pasted (`code#state`).
pub async fn login(prompt: impl FnOnce(&str) -> io::Result<String>) -> Result<(), ProviderError> {
    login_with(
        &crate::network::plain(),
        &OAuthEndpoints::default(),
        &AuthStore::new(AuthStore::default_path()),
        prompt,
    )
    .await
}

pub async fn login_with(
    http: &reqwest::Client,
    endpoints: &OAuthEndpoints,
    store: &AuthStore,
    prompt: impl FnOnce(&str) -> io::Result<String>,
) -> Result<(), ProviderError> {
    let attempt = LoginAttempt::with(http.clone(), endpoints.clone())?;
    let pasted = prompt(attempt.url())
        .map_err(|error| auth_error(format!("cannot read the code: {error}")))?;
    attempt.finish(store, &pasted).await
}

/// A PKCE login in two steps, for a client that cannot wait for the code in place (the terminal
/// client's `/login`): the URL to open, then the code the user pasted.
#[derive(Debug)]
pub struct LoginAttempt {
    url: String,
    verifier: String,
    state: String,
    http: reqwest::Client,
    endpoints: OAuthEndpoints,
}

impl LoginAttempt {
    /// A new attempt on Anthropic's endpoints, with its own verifier and state.
    ///
    /// # Errors
    /// No randomness.
    pub fn begin() -> Result<Self, ProviderError> {
        Self::with(crate::network::plain(), OAuthEndpoints::default())
    }

    /// A new attempt on `endpoints`.
    ///
    /// # Errors
    /// No randomness, or an authorize URL that does not parse.
    pub fn with(http: reqwest::Client, endpoints: OAuthEndpoints) -> Result<Self, ProviderError> {
        let verifier = random_token()?;
        let state = random_token()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let url = reqwest::Url::parse_with_params(
            &endpoints.authorize_url,
            [
                ("code", "true"),
                ("client_id", CLIENT_ID),
                ("response_type", "code"),
                ("redirect_uri", &endpoints.redirect_uri),
                ("scope", SCOPES),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("state", &state),
            ],
        )
        .map_err(|error| auth_error(format!("invalid authorize URL: {error}")))?;
        Ok(Self {
            url: url.into(),
            verifier,
            state,
            http,
            endpoints,
        })
    }

    /// The URL the user opens to authorize tmrw.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Exchanges the code the browser showed (`code#state`) for tokens, saved in `store`.
    ///
    /// # Errors
    /// The code is empty, belongs to another attempt, or is refused.
    pub async fn finish(self, store: &AuthStore, pasted: &str) -> Result<(), ProviderError> {
        let (code, pasted_state) = pasted
            .trim()
            .split_once('#')
            .unwrap_or((pasted.trim(), self.state.as_str()));
        if pasted_state != self.state {
            return Err(auth_error(
                "the pasted code does not match this login attempt",
            ));
        }
        if code.is_empty() {
            return Err(auth_error("no code was pasted"));
        }
        let tokens = request_tokens(
            &self.http,
            &self.endpoints,
            json!({
                "grant_type": "authorization_code",
                "code": code,
                "state": self.state,
                "client_id": CLIENT_ID,
                "redirect_uri": self.endpoints.redirect_uri,
                "code_verifier": self.verifier,
            }),
            None,
        )
        .await?;
        store.save_oauth(&tokens)
    }
}

/// Stores an API key the user chose to bill through, in place of any subscription login in tmrw's
/// auth file. `read_key` returns the key, for example read from stdin.
pub fn login_api_key(read_key: impl FnOnce() -> io::Result<String>) -> Result<(), ProviderError> {
    let key = read_key().map_err(|error| auth_error(format!("cannot read the key: {error}")))?;
    AuthStore::new(AuthStore::default_path()).save_api_key(&Secret::new(key.trim()))
}

pub(crate) async fn refresh(
    http: &reqwest::Client,
    endpoints: &OAuthEndpoints,
    tokens: &OAuthTokens,
) -> Result<OAuthTokens, ProviderError> {
    request_tokens(
        http,
        endpoints,
        json!({
            "grant_type": "refresh_token",
            "refresh_token": tokens.refresh,
            "client_id": CLIENT_ID,
        }),
        Some(&tokens.refresh),
    )
    .await
}

/// The tokens of `file`, refreshed only when the access token expires within the margin or by
/// `after`. The
/// refresh token is shared with the fork or Claude Code and rotates, so the exchange runs under
/// the file lock, after re-reading the file, and its result goes back to the file the login came
/// from: one rotation however many callers ask at once.
pub(crate) async fn renew(
    http: &reqwest::Client,
    endpoints: &OAuthEndpoints,
    file: &TokenFile,
    tokens: OAuthTokens,
    after: u64,
) -> Result<OAuthTokens, ProviderError> {
    if fresh_enough(tokens.expires, after) {
        return Ok(tokens);
    }
    let _lock = file.lock().await?;
    let current = file
        .read()?
        .ok_or_else(|| auth_error("the Claude login disappeared; run `tmrw login`"))?;
    if fresh_enough(current.expires, after) {
        return Ok(current);
    }
    let renewed = refresh(http, endpoints, &current).await?;
    file.write(&renewed)?;
    Ok(renewed)
}

/// Whether a token that expires at `expires` is kept: it outlives the margin, and `after` (Unix
/// milliseconds; 0 for no such floor).
pub(crate) fn fresh_enough(expires: u64, after: u64) -> bool {
    expires > (now_ms() + REFRESH_MARGIN_MS).max(after)
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Secret,
    refresh_token: Option<Secret>,
    expires_in: Option<u64>,
}

/// `previous_refresh` is kept when the endpoint does not rotate the refresh token.
async fn request_tokens(
    http: &reqwest::Client,
    endpoints: &OAuthEndpoints,
    body: Value,
    previous_refresh: Option<&Secret>,
) -> Result<OAuthTokens, ProviderError> {
    let response = http
        .post(&endpoints.token_url)
        .header("content-type", "application/json")
        .header("user-agent", crate::anthropic::USER_AGENT)
        .body(body.to_string())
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
        let code = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|body| body["error"].as_str().map(str::to_owned))
            .unwrap_or_default();
        return Err(ProviderError {
            kind: if status.as_u16() == 429 {
                ErrorKind::RateLimited
            } else {
                ErrorKind::Auth
            },
            message: format!("OAuth token endpoint returned {status} {code}")
                .trim()
                .to_owned(),
        });
    }
    let parsed: TokenResponse = serde_json::from_str(&text)
        .map_err(|_| auth_error("OAuth token endpoint returned an unreadable response"))?;
    Ok(OAuthTokens {
        access: parsed.access_token,
        refresh: parsed
            .refresh_token
            .or_else(|| previous_refresh.cloned())
            .ok_or_else(|| auth_error("OAuth token endpoint returned no refresh token"))?,
        expires: now_ms() + parsed.expires_in.unwrap_or(DEFAULT_LIFETIME_SECS) * 1000,
    })
}

fn random_token() -> Result<String, ProviderError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| auth_error(format!("no randomness: {error}")))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(crate) fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(|| home_dir().join(".local").join("share"), PathBuf::from)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME").unwrap_or_default().into()
}

/// Millisecond timestamps are integers, but a JSON writer may have emitted `1.7e12`.
fn millis(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_f64().map(|float| float as u64))
}

/// A missing file is `None`; an unreadable or malformed one is an error.
pub(crate) fn read_json(path: &Path) -> Result<Option<Value>, ProviderError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(auth_error(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|_| auth_error(format!("{} is not valid JSON", path.display())))
}

/// Writes a sibling temp file with `mode` from creation, then renames it over `path`.
pub(crate) fn write_atomic(path: &Path, content: &Value, mode: u32) -> Result<(), ProviderError> {
    let fail = |error: io::Error| auth_error(format!("cannot write {}: {error}", path.display()));
    let bytes = serde_json::to_vec_pretty(content).map_err(|error| fail(error.into()))?;
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(fail)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let temp = path.with_file_name(name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&temp)
        .map_err(fail)?;
    // `mode` only applies to a new file; a leftover temp file may have other permissions.
    file.set_permissions(std::fs::Permissions::from_mode(mode))
        .and_then(|()| file.write_all(&bytes))
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&temp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })
        .map_err(fail)
}

pub(crate) fn auth_error(message: impl Into<String>) -> ProviderError {
    ProviderError {
        kind: ErrorKind::Auth,
        message: message.into(),
    }
}
