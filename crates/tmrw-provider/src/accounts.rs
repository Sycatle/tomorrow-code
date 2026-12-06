//! Named accounts (ADR 0016): the registry of accounts of each provider, the logins that create
//! them, the import of the stores that already exist, and the order in which a request moves to
//! the next account when a subscription window is exhausted.
//!
//! The registry holds no secret. An account points at the file that holds its tokens: tmrw's own
//! file for a login, or the fork's or Claude Code's file for an import, which a refresh keeps
//! rewriting in place because the refresh token is shared with them (ADR 0004).

use crate::ProviderError;
use crate::auth::{
    self, AuthStore, OAuthEndpoints, StoredCredential, TokenFile, auth_error, lock_beside, now_ms,
    read_json, write_atomic,
};
use crate::delegation::Delegation;
use crate::quota::Quota;
use crate::secret::Secret;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

pub const ANTHROPIC: &str = "anthropic";
pub const OPENAI: &str = "openai";
pub const GEMINI: &str = "gemini";
const REGISTRY_VERSION: u32 = 1;
const MAX_NAME_LEN: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// A subscription login: it has quota windows and refreshes.
    Oauth,
    /// Per-token billing, only ever used when the user chose it.
    ApiKey,
}

/// Where the tokens of an account live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// A file of tmrw's own: `tmrw login`, or the file it wrote before accounts existed.
    Tmrw,
    /// The `anthropic` or `openai` entry of the fork's `auth.json`.
    Fork,
    /// The `claudeAiOauth` entry of a Claude Code `.credentials.json`, from `~/.claude` or any
    /// `CLAUDE_CONFIG_DIR`.
    ClaudeCode,
    /// Codex CLI's `~/.codex/auth.json` (or `$CODEX_HOME`): a ChatGPT subscription login.
    Codex,
    /// Gemini CLI's `~/.gemini/oauth_creds.json`: a Google login. Experimental: the file does
    /// not exist when Gemini CLI keeps its login in the keychain or encrypted storage.
    GeminiCli,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tmrw => "tmrw",
            Self::Fork => "fork",
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini-cli",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub provider: String,
    pub name: String,
    pub method: Method,
    pub source: Source,
    /// The token file. Its content is never copied into the registry.
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<Quota>,
}

/// What `auth list` can say about the tokens of an account without showing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenState {
    /// The access token is valid until this Unix time (milliseconds).
    Valid(u64),
    /// The access token ran out; the next request refreshes it.
    Expired(u64),
    ApiKey,
    /// The file, or the login in it, is gone.
    Missing,
}

impl Account {
    pub(crate) fn token_file(&self) -> TokenFile {
        match (self.provider.as_str(), self.source) {
            (_, Source::ClaudeCode) => TokenFile::claude_code(&self.path),
            (_, Source::Codex) => TokenFile::codex(&self.path),
            (_, Source::GeminiCli) => TokenFile::gemini_cli(&self.path),
            (OPENAI, _) => TokenFile::entry(&self.path, auth::OPENAI_KEY),
            (GEMINI, _) => TokenFile::entry(&self.path, auth::GEMINI_KEY),
            _ => TokenFile::fork(&self.path),
        }
    }

    /// The store of an API-key account or of a tmrw login.
    pub(crate) fn auth_store(&self) -> AuthStore {
        AuthStore::for_provider(&self.path, &self.provider)
    }

    /// `max (default_claude_max_5x)` when the store records it, as Claude Code's does.
    pub fn subscription(&self) -> Option<String> {
        match self.method {
            Method::Oauth => self.token_file().subscription(),
            Method::ApiKey => None,
        }
    }

    pub fn token_state(&self) -> TokenState {
        match self.method {
            Method::ApiKey => match self.auth_store().load() {
                Ok(Some(StoredCredential::ApiKey(_))) => TokenState::ApiKey,
                _ => TokenState::Missing,
            },
            Method::Oauth => {
                let expires = match self.token_file().read() {
                    Ok(Some(tokens)) => Some(tokens.expires),
                    _ => self.delegation().map(|delegation| delegation.token.expires),
                };
                match expires {
                    Some(expires) if expires > now_ms() => TokenState::Valid(expires),
                    Some(expires) => TokenState::Expired(expires),
                    None => TokenState::Missing,
                }
            }
        }
    }

    /// The holder and access token of a delegated login: this machine holds no refresh token.
    pub fn delegation(&self) -> Option<Delegation> {
        (self.method == Method::Oauth)
            .then(|| Delegation::read(&self.path).ok().flatten())
            .flatten()
    }

    /// Two stores that hold the same refresh token are one login: a refresh through one
    /// invalidates the other.
    pub fn same_login(&self, other: &Account) -> bool {
        let refresh = |account: &Account| {
            (account.method == Method::Oauth)
                .then(|| account.token_file().read().ok().flatten())
                .flatten()
                .map(|tokens| tokens.refresh)
        };
        refresh(self).is_some_and(|mine| refresh(other) == Some(mine))
    }
}

/// The content of `accounts.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    #[serde(default)]
    pub version: u32,
    /// The account a provider uses when nothing else chooses one.
    #[serde(default)]
    pub default: BTreeMap<String, String>,
    /// The order in which a request moves on when the current account's window is exhausted.
    #[serde(default)]
    pub failover: BTreeMap<String, Vec<String>>,
    /// Providers whose failover may land on an API-key account, which bills per token.
    #[serde(default)]
    pub api_key_failover: BTreeSet<String>,
    #[serde(default)]
    pub accounts: Vec<Account>,
}

impl Registry {
    pub fn get(&self, provider: &str, name: &str) -> Option<&Account> {
        self.of(provider)
            .into_iter()
            .find(|account| account.name == name)
    }

    pub fn of(&self, provider: &str) -> Vec<&Account> {
        self.accounts
            .iter()
            .filter(|account| account.provider == provider)
            .collect()
    }

    /// The account used when nothing chooses one: the declared default, else the first.
    pub fn default_of(&self, provider: &str) -> Option<&Account> {
        self.default
            .get(provider)
            .and_then(|name| self.get(provider, name))
            .or_else(|| self.of(provider).first().copied())
    }

    /// The accounts to try, in order: the chosen one (or the provider's default), then the
    /// failover list. An API-key account only follows when the provider opted into it. Empty when
    /// the provider has no account and none was asked for.
    pub fn plan(&self, provider: &str, chosen: Option<&str>) -> Result<Vec<Account>, String> {
        let selected = match chosen {
            Some(name) => Some(self.get(provider, name).ok_or_else(|| {
                let known = self.of(provider).iter().map(|a| a.name.as_str()).collect::<Vec<_>>();
                match known.is_empty() {
                    true => format!(
                        "no {provider} account named '{name}': none is registered (run `tmrw auth import` or `tmrw login --account {name}`)"
                    ),
                    false => format!(
                        "no {provider} account named '{name}' (known: {})",
                        known.join(", ")
                    ),
                }
            })?),
            None => self.default_of(provider),
        };
        let Some(selected) = selected else {
            return Ok(Vec::new());
        };
        let opted_in = self.api_key_failover.contains(provider);
        let next = self
            .failover
            .get(provider)
            .into_iter()
            .flatten()
            .filter(|name| **name != selected.name)
            .filter_map(|name| self.get(provider, name))
            .filter(|account| account.method == Method::Oauth || opted_in);
        Ok(std::iter::once(selected).chain(next).cloned().collect())
    }

    /// Adds the account, or replaces the one of that name. The first account of a provider
    /// becomes its default.
    pub fn upsert(&mut self, account: Account) {
        self.default
            .entry(account.provider.clone())
            .or_insert_with(|| account.name.clone());
        match self
            .accounts
            .iter_mut()
            .find(|known| known.provider == account.provider && known.name == account.name)
        {
            Some(known) => *known = account,
            None => self.accounts.push(account),
        }
    }

    pub fn remove(&mut self, provider: &str, name: &str) -> Option<Account> {
        let at = self
            .accounts
            .iter()
            .position(|account| account.provider == provider && account.name == name)?;
        let removed = self.accounts.remove(at);
        if self
            .default
            .get(provider)
            .is_some_and(|default| default == name)
        {
            self.default.remove(provider);
            let first = self
                .of(provider)
                .first()
                .map(|account| account.name.clone());
            if let Some(first) = first {
                self.default.insert(provider.to_owned(), first);
            }
        }
        if let Some(order) = self.failover.get_mut(provider) {
            order.retain(|known| known != name);
        }
        Some(removed)
    }

    pub fn set_default(&mut self, provider: &str, name: &str) -> Result<(), ProviderError> {
        self.require(provider, name)?;
        self.default.insert(provider.to_owned(), name.to_owned());
        Ok(())
    }

    /// Declares the failover order. An API-key account in it needs `allow_api_key`.
    pub fn set_failover(
        &mut self,
        provider: &str,
        names: &[String],
        allow_api_key: bool,
    ) -> Result<(), ProviderError> {
        let mut order = Vec::new();
        for name in names {
            if self.require(provider, name)?.method == Method::ApiKey && !allow_api_key {
                return Err(auth_error(format!(
                    "'{name}' is an API-key account and bills per token: pass --allow-api-key to put it in the failover order"
                )));
            }
            if !order.contains(name) {
                order.push(name.clone());
            }
        }
        self.failover.insert(provider.to_owned(), order);
        match allow_api_key {
            true => self.api_key_failover.insert(provider.to_owned()),
            false => self.api_key_failover.remove(provider),
        };
        Ok(())
    }

    fn require(&self, provider: &str, name: &str) -> Result<&Account, ProviderError> {
        self.get(provider, name)
            .ok_or_else(|| auth_error(format!("no {provider} account named '{name}'")))
    }
}

/// The registry file, `accounts.json`, always 0600. Every change takes the file lock and re-reads
/// the registry, so concurrent `tmrw` processes (a quota update, a login) do not lose each other's
/// writes.
#[derive(Debug, Clone)]
pub struct AccountRegistry {
    path: PathBuf,
}

impl AccountRegistry {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// An absent file is an empty registry.
    pub fn load(&self) -> Result<Registry, ProviderError> {
        let Some(root) = read_json(&self.path)? else {
            return Ok(Registry::default());
        };
        serde_json::from_value(root).map_err(|error| {
            auth_error(format!(
                "{} is not an account registry: {error}",
                self.path.display()
            ))
        })
    }

    pub async fn update<T>(
        &self,
        change: impl FnOnce(&mut Registry) -> Result<T, ProviderError>,
    ) -> Result<T, ProviderError> {
        if let Some(dir) = self.path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|error| auth_error(format!("cannot create {}: {error}", dir.display())))?;
        }
        let _lock = lock_beside(&self.path).await?;
        let mut registry = self.load()?;
        let value = change(&mut registry)?;
        registry.version = REGISTRY_VERSION;
        let content = serde_json::to_value(&registry)
            .map_err(|error| auth_error(format!("cannot encode the registry: {error}")))?;
        write_atomic(&self.path, &content, 0o600)?;
        Ok(value)
    }

    /// Stores what the last response said about the windows of an account, for the router to
    /// spread load by remaining quota. An account removed in the meantime is ignored.
    pub async fn record_quota(
        &self,
        provider: &str,
        name: &str,
        quota: Quota,
    ) -> Result<(), ProviderError> {
        self.update(|registry| {
            if let Some(account) = registry
                .accounts
                .iter_mut()
                .find(|account| account.provider == provider && account.name == name)
            {
                account.quota = Some(quota);
            }
            Ok(())
        })
        .await
    }
}

/// The accounts a provider tries for one request, the selected one first.
#[derive(Debug, Clone)]
pub struct AccountPlan {
    pub chain: Vec<Account>,
    pub registry: AccountRegistry,
}

impl AccountPlan {
    /// `None` for an empty chain: the provider then reads the sources it always read.
    pub fn new(chain: Vec<Account>, registry: AccountRegistry) -> Option<Self> {
        (!chain.is_empty()).then_some(Self { chain, registry })
    }
}

/// `[a-z0-9_-]`, 1 to 32 characters, not starting with `-`: the name is also a file name.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && !name.starts_with('-')
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_')
}

/// Signs in to an account of `provider` and registers it: the tokens go to
/// `<accounts_dir>/<provider>/<name>.json`, or stay in the account's own file when a login of
/// that name exists already. `prompt` is the PKCE prompt of [`crate::login_with`].
pub async fn login_account(
    http: &reqwest::Client,
    endpoints: &OAuthEndpoints,
    registry: &AccountRegistry,
    accounts_dir: &Path,
    name: &str,
    prompt: impl FnOnce(&str) -> io::Result<String>,
) -> Result<Account, ProviderError> {
    let path = store_path(registry, ANTHROPIC, accounts_dir, name)?;
    auth::login_with(http, endpoints, &AuthStore::new(&path), prompt).await?;
    register(registry, ANTHROPIC, name, Method::Oauth, path).await
}

/// Signs in to ChatGPT or Google natively (OAuth with a redirect to this machine, or the code
/// pasted) and registers the account. `paste` gets the URL to open.
pub async fn login_account_native(
    registry: &AccountRegistry,
    provider: &str,
    accounts_dir: &Path,
    name: &str,
    paste: impl FnOnce(&str) -> io::Result<String> + Send + 'static,
) -> Result<Account, ProviderError> {
    let path = store_path(registry, provider, accounts_dir, name)?;
    crate::loopback::login(provider, &path, paste).await?;
    register(registry, provider, name, Method::Oauth, path).await
}

/// [`login_account`] against Anthropic's real OAuth endpoints.
pub async fn login_account_default(
    registry: &AccountRegistry,
    accounts_dir: &Path,
    name: &str,
    prompt: impl FnOnce(&str) -> io::Result<String>,
) -> Result<Account, ProviderError> {
    login_account(
        &crate::network::plain(),
        &OAuthEndpoints::default(),
        registry,
        accounts_dir,
        name,
        prompt,
    )
    .await
}

/// Like [`login_account`] for an API key the user chose to bill through.
pub async fn login_account_api_key(
    registry: &AccountRegistry,
    accounts_dir: &Path,
    name: &str,
    read_key: impl FnOnce() -> io::Result<String>,
) -> Result<Account, ProviderError> {
    login_account_api_key_for(registry, ANTHROPIC, accounts_dir, name, read_key).await
}

/// [`login_account_api_key`] for any provider.
pub async fn login_account_api_key_for(
    registry: &AccountRegistry,
    provider: &str,
    accounts_dir: &Path,
    name: &str,
    read_key: impl FnOnce() -> io::Result<String>,
) -> Result<Account, ProviderError> {
    let path = store_path(registry, provider, accounts_dir, name)?;
    let key = read_key().map_err(|error| auth_error(format!("cannot read the key: {error}")))?;
    AuthStore::for_provider(&path, provider).save_api_key(&Secret::new(key.trim()))?;
    register(registry, provider, name, Method::ApiKey, path).await
}

/// Where the login of `name` is stored. A name already taken by an import cannot be logged in
/// again: its tokens belong to the fork or Claude Code.
fn store_path(
    registry: &AccountRegistry,
    provider: &str,
    accounts_dir: &Path,
    name: &str,
) -> Result<PathBuf, ProviderError> {
    if !is_valid_name(name) {
        return Err(auth_error(format!(
            "'{name}' is not an account name: use 1 to {MAX_NAME_LEN} of a-z, 0-9, '-' and '_'"
        )));
    }
    match registry.load()?.get(provider, name) {
        Some(account) if account.source != Source::Tmrw => Err(auth_error(format!(
            "account '{name}' was imported from {}: remove it with `tmrw auth logout --account {name}` first",
            account.source.label()
        ))),
        Some(account) => Ok(account.path.clone()),
        None => Ok(accounts_dir.join(provider).join(format!("{name}.json"))),
    }
}

async fn register(
    registry: &AccountRegistry,
    provider: &str,
    name: &str,
    method: Method,
    path: PathBuf,
) -> Result<Account, ProviderError> {
    let account = Account {
        provider: provider.into(),
        name: name.into(),
        method,
        source: Source::Tmrw,
        path,
        quota: None,
    };
    registry
        .update(|registry| {
            registry.upsert(account.clone());
            Ok(())
        })
        .await?;
    Ok(account)
}

#[derive(Debug)]
pub struct Imported {
    pub account: Account,
    /// False when the same store was imported before.
    pub added: bool,
    /// The account that holds the same login, when there is one.
    pub same_login: Option<String>,
}

/// Registers an existing store as the account `name`. The tokens stay where they are.
pub async fn import(
    registry: &AccountRegistry,
    source: Source,
    path: &Path,
    name: &str,
) -> Result<Imported, ProviderError> {
    import_account(registry, ANTHROPIC, source, path, name).await
}

/// [`import`] for any provider. Only a subscription login is taken from a foreign store: an API
/// key found there is left alone and has to be registered with an explicit API-key login.
pub async fn import_account(
    registry: &AccountRegistry,
    provider: &str,
    source: Source,
    path: &Path,
    name: &str,
) -> Result<Imported, ProviderError> {
    if !is_valid_name(name) {
        return Err(auth_error(format!(
            "'{name}' is not an account name: use 1 to {MAX_NAME_LEN} of a-z, 0-9, '-' and '_'"
        )));
    }
    let account = Account {
        provider: provider.into(),
        name: name.into(),
        method: Method::Oauth,
        source,
        path: path.into(),
        quota: None,
    };
    let method = match (source, account.auth_store().load()) {
        (Source::Tmrw, Ok(Some(StoredCredential::ApiKey(_)))) => Method::ApiKey,
        _ if account.token_file().read()?.is_some() => Method::Oauth,
        (Source::Tmrw, _) if Delegation::read(path)?.is_some() => Method::Oauth,
        _ => {
            return Err(auth_error(format!(
                "no {} subscription login in {}",
                match provider {
                    OPENAI => "ChatGPT",
                    GEMINI => "Google",
                    _ => "Claude",
                },
                path.display()
            )));
        }
    };
    let account = Account { method, ..account };
    // A delegation sent by `tmrw remote add` takes the place of the login sent before it.
    let delegated = account.delegation().is_some();
    registry
        .update(|registry| {
            if let Some(known) = registry
                .of(provider)
                .into_iter()
                .find(|known| known.source == source && known.path == account.path)
            {
                return Ok(Imported {
                    account: known.clone(),
                    added: false,
                    same_login: None,
                });
            }
            if registry.get(provider, name).is_some() && !delegated {
                return Err(auth_error(format!(
                    "an account named '{name}' already exists with another store"
                )));
            }
            let same_login = registry
                .of(provider)
                .into_iter()
                .find(|known| known.same_login(&account))
                .map(|known| known.name.clone());
            registry.upsert(account.clone());
            Ok(Imported {
                account: account.clone(),
                added: true,
                same_login,
            })
        })
        .await
}

#[derive(Debug)]
pub struct LoggedOut {
    pub account: Account,
    /// True when tmrw's own tokens were deleted; an import leaves its origin untouched.
    pub tokens_removed: bool,
}

/// Forgets an account. The tokens of a tmrw login are deleted; those of an import belong to the
/// fork or Claude Code and stay.
pub async fn logout(registry: &AccountRegistry, name: &str) -> Result<LoggedOut, ProviderError> {
    logout_account(registry, ANTHROPIC, name).await
}

/// [`logout`] for any provider.
pub async fn logout_account(
    registry: &AccountRegistry,
    provider: &str,
    name: &str,
) -> Result<LoggedOut, ProviderError> {
    let account = registry
        .update(|registry| {
            registry
                .remove(provider, name)
                .ok_or_else(|| auth_error(format!("no {provider} account named '{name}'")))
        })
        .await?;
    let tokens_removed = account.source == Source::Tmrw;
    if tokens_removed {
        account.auth_store().remove()?;
    }
    Ok(LoggedOut {
        account,
        tokens_removed,
    })
}
