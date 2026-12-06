//! Delegated accounts (decision « Comptes OAuth sur plusieurs hôtes »): a host holds only the
//! access token of a subscription login and the name of the machine that holds its refresh token.
//! When the token nears its expiry, or the API refuses it, the host asks the holder for a fresh
//! one; the holder renews under its own lock, so the refresh token rotates in one place only.
//! Cut off from the holder, the host lives on the token it has until it expires.
//!
//! The holder is often out of the host's reach (behind a NAT, a laptop): it pushes the fresh
//! token over the bridge it opens to the host (`account.delegate`), and the host never connects
//! back. Claude, ChatGPT (Codex) and Google (Gemini) logins are delegated the same way.

use crate::ProviderError;
use crate::accounts::{Account, Method};
use crate::auth::{self, OAuthEndpoints, REFRESH_MARGIN_MS, auth_error, lock_beside, now_ms};
use crate::secret::Secret;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::fmt;
use std::path::Path;

/// A delegated account's file is `{"<provider>": {"type": "delegated", ...}}`.
const TYPE: &str = "delegated";

/// An access token without its refresh token: what the holder hands out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessToken {
    pub access: Secret,
    /// Unix time in milliseconds.
    pub expires: u64,
    /// The ChatGPT account the token belongs to, which a ChatGPT request names.
    pub account_id: Option<String>,
}

/// The file of a delegated account: the access token in use and the machine that renews it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegation {
    pub provider: String,
    pub token: AccessToken,
    /// The holder as the host reaches it over SSH.
    pub holder: String,
    /// When the host received the token (Unix milliseconds; 0 when unknown): with `expires`, the
    /// lifetime the holder renews the token against.
    pub received: u64,
}

impl Delegation {
    pub fn new(provider: impl Into<String>, token: AccessToken, holder: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            token,
            holder: holder.into(),
            received: now_ms(),
        }
    }

    /// Whether less than a quarter of the token's lifetime is left at `now` (Unix milliseconds):
    /// its holder then pushes a fresh one. A token of unknown age is due within the margin.
    pub fn due(&self, now: u64) -> bool {
        let left = self.token.expires.saturating_sub(now);
        match self.received {
            0 => left <= REFRESH_MARGIN_MS,
            received => left < self.token.expires.saturating_sub(received) / 4,
        }
    }

    /// `None` when the file is missing or holds another kind of login.
    pub fn read(path: &Path) -> Result<Option<Self>, ProviderError> {
        let Some(root) = auth::read_json(path)? else {
            return Ok(None);
        };
        let Some((provider, entry)) = root
            .as_object()
            .and_then(|entries| entries.iter().find(|(_, entry)| entry["type"] == TYPE))
        else {
            return Ok(None);
        };
        let text = |name: &str| entry[name].as_str().filter(|value| !value.is_empty());
        let (Some(access), Some(holder), Some(expires)) =
            (text("access"), text("holder"), entry["expires"].as_u64())
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            received: entry["received"].as_u64().unwrap_or_default(),
            ..Self::new(
                provider.as_str(),
                AccessToken {
                    access: Secret::new(access),
                    expires,
                    account_id: text("account_id").map(str::to_owned),
                },
                holder,
            )
        }))
    }

    /// The content of the file, as it travels to the host.
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(&self.json()).unwrap_or_default()
    }

    fn json(&self) -> Value {
        let mut entry = json!({
            "type": TYPE,
            "access": self.token.access,
            "expires": self.token.expires,
            "holder": self.holder,
            "received": self.received,
        });
        if let Some(id) = &self.token.account_id {
            entry["account_id"] = json!(id);
        }
        json!({ self.provider.as_str(): entry })
    }

    fn write(&self, path: &Path) -> Result<(), ProviderError> {
        auth::write_atomic(path, &self.json(), 0o600)
    }
}

/// The way to the holder of delegated accounts: in use, none (the holder pushes, see
/// [`Pushed`]); a double in the tests.
pub trait TokenHolder: Send + Sync + fmt::Debug {
    /// A fresh access token of `account` from `holder`; the reason when the holder cannot be
    /// reached or refuses. The reason never carries a token.
    fn fresh<'a>(
        &'a self,
        holder: &'a str,
        account: &'a Account,
    ) -> BoxFuture<'a, Result<AccessToken, String>>;

    /// The error once the token expired and the holder is still out of reach.
    fn unreachable(&self, holder: &str) -> String {
        format!("delegated account: the workstation {holder} is unreachable")
    }
}

/// The host's holder when the holder pushes its tokens: nothing to ask, the host waits for the
/// next push and lives on the token it has meanwhile.
#[derive(Debug, Default)]
pub struct Pushed;

impl TokenHolder for Pushed {
    fn fresh<'a>(
        &'a self,
        holder: &'a str,
        _: &'a Account,
    ) -> BoxFuture<'a, Result<AccessToken, String>> {
        Box::pin(async move { Err(format!("waiting for {holder} to push a fresh token")) })
    }
}

/// The holder's side: the access token of a local subscription login of `account` (Claude,
/// ChatGPT or Google), renewed under its lock when it nears its expiry. Never the refresh token.
pub async fn issue_access(account: &Account) -> Result<AccessToken, ProviderError> {
    issue_access_after(account, 0).await
}

/// [`issue_access`], renewed as well when the token would not outlive `after` (Unix
/// milliseconds): the holder replaces a token a host has used most of.
pub async fn issue_access_after(
    account: &Account,
    after: u64,
) -> Result<AccessToken, ProviderError> {
    if Delegation::read(&account.path)?.is_some() {
        return Err(no_refresh(account));
    }
    match account.provider.as_str() {
        crate::OPENAI => crate::OpenAiProvider::new().issue(account, after).await,
        crate::GEMINI => crate::GeminiProvider::new().issue(account, after).await,
        _ => {
            issue_access_with(
                &crate::network::plain(),
                &OAuthEndpoints::default(),
                account,
                after,
            )
            .await
        }
    }
}

fn no_refresh(account: &Account) -> ProviderError {
    auth_error(format!(
        "account '{}' holds no refresh token here",
        account.name
    ))
}

/// The host's side of a push: the fresh token of the delegated `account` takes the place of the
/// one in use, the holder kept. Refused for an account that is not delegated here.
pub async fn receive(account: &Account, token: AccessToken) -> Result<(), ProviderError> {
    let _lock = lock_beside(&account.path).await?;
    let current = Delegation::read(&account.path)?
        .ok_or_else(|| auth_error(format!("account '{}' is not delegated here", account.name)))?;
    Delegation::new(current.provider, token, current.holder).write(&account.path)
}

pub async fn issue_access_with(
    http: &reqwest::Client,
    endpoints: &OAuthEndpoints,
    account: &Account,
    after: u64,
) -> Result<AccessToken, ProviderError> {
    if account.method != Method::Oauth || Delegation::read(&account.path)?.is_some() {
        return Err(no_refresh(account));
    }
    let file = account.token_file();
    let tokens = file
        .read()?
        .ok_or_else(|| auth_error(format!("account '{}' has no login", account.name)))?;
    let tokens = auth::renew(http, endpoints, &file, tokens, after).await?;
    Ok(AccessToken {
        access: tokens.access,
        expires: tokens.expires,
        account_id: None,
    })
}

/// The host's side: the access token of the delegated `account`, asked of its holder when it
/// nears its expiry or when the API refused `refused`. Out of reach, the holder leaves the token
/// in use until it expires.
pub(crate) async fn delegated_access(
    holder: &dyn TokenHolder,
    account: &Account,
    refused: Option<&Secret>,
) -> Result<Secret, ProviderError> {
    let missing = || auth_error(format!("account '{}' is no longer delegated", account.name));
    let usable = |current: &Delegation| match refused {
        Some(refused) => current.token.access != *refused,
        None => current.token.expires > now_ms() + REFRESH_MARGIN_MS,
    };
    let current = Delegation::read(&account.path)?.ok_or_else(missing)?;
    if usable(&current) {
        return Ok(current.token.access);
    }
    let _lock = lock_beside(&account.path).await?;
    // Another session of this host may have asked in the meantime.
    let current = Delegation::read(&account.path)?.ok_or_else(missing)?;
    if usable(&current) {
        return Ok(current.token.access);
    }
    match holder.fresh(&current.holder, account).await {
        Ok(token) => {
            let renewed = Delegation::new(current.provider, token, current.holder);
            renewed.write(&account.path)?;
            Ok(renewed.token.access)
        }
        Err(reason) => {
            tracing::warn!(
                account = %account.name,
                holder = %current.holder,
                "no fresh token from the holder: {reason}"
            );
            if refused.is_none() && current.token.expires > now_ms() {
                return Ok(current.token.access);
            }
            Err(auth_error(holder.unreachable(&current.holder)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Source;
    use std::sync::Mutex;

    #[derive(Debug)]
    struct FakeHolder {
        answer: Option<AccessToken>,
        asked: Mutex<Vec<String>>,
    }

    impl TokenHolder for FakeHolder {
        fn fresh<'a>(
            &'a self,
            holder: &'a str,
            _: &'a Account,
        ) -> BoxFuture<'a, Result<AccessToken, String>> {
            self.asked.lock().unwrap().push(holder.to_owned());
            let answer = self
                .answer
                .clone()
                .ok_or_else(|| "ssh: no route".to_owned());
            Box::pin(async move { answer })
        }
    }

    fn holder(answer: Option<(&str, u64)>) -> FakeHolder {
        FakeHolder {
            answer: answer.map(|(access, expires)| AccessToken {
                access: Secret::new(access),
                expires,
                account_id: None,
            }),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn delegated(dir: &Path, access: &str, expires: u64) -> Account {
        let path = dir.join("auth.json");
        Delegation::new(
            crate::ANTHROPIC,
            AccessToken {
                access: Secret::new(access),
                expires,
                account_id: None,
            },
            "poste",
        )
        .write(&path)
        .unwrap();
        Account {
            provider: crate::ANTHROPIC.into(),
            name: "work".into(),
            method: Method::Oauth,
            source: Source::Tmrw,
            path,
            quota: None,
        }
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tmrw-delegation-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_file_round_trips_without_a_refresh_token() {
        let dir = dir("file");
        let account = delegated(&dir, "acc", 42);
        let read = Delegation::read(&account.path).unwrap().unwrap();
        assert_eq!(read.holder, "poste");
        assert_eq!(read.token.expires, 42);
        let text = std::fs::read_to_string(&account.path).unwrap();
        assert!(!text.contains("refresh"));
        assert!(account.token_file().read().unwrap().is_none());
    }

    #[tokio::test]
    async fn a_valid_token_is_used_without_asking_the_holder() {
        let dir = dir("valid");
        let account = delegated(&dir, "acc", now_ms() + 3_600_000);
        let holder = holder(None);
        let access = delegated_access(&holder, &account, None).await.unwrap();
        assert_eq!(access.expose(), "acc");
        assert!(holder.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_token_near_its_expiry_is_renewed_by_the_holder_and_stored() {
        let dir = dir("near");
        let account = delegated(&dir, "old", now_ms() + 10_000);
        let holder = holder(Some(("new", now_ms() + 3_600_000)));
        let access = delegated_access(&holder, &account, None).await.unwrap();
        assert_eq!(access.expose(), "new");
        assert_eq!(*holder.asked.lock().unwrap(), ["poste"]);
        let stored = Delegation::read(&account.path).unwrap().unwrap();
        assert_eq!(stored.token.access.expose(), "new");
        assert_eq!(stored.holder, "poste");
    }

    #[tokio::test]
    async fn a_refused_token_is_renewed_even_before_its_expiry() {
        let dir = dir("refused");
        let account = delegated(&dir, "old", now_ms() + 3_600_000);
        let holder = holder(Some(("new", now_ms() + 3_600_000)));
        let access = delegated_access(&holder, &account, Some(&Secret::new("old")))
            .await
            .unwrap();
        assert_eq!(access.expose(), "new");
    }

    #[tokio::test]
    async fn an_unreachable_holder_leaves_the_token_until_it_expires() {
        let dir = dir("unreachable");
        let holder = holder(None);
        let account = delegated(&dir, "old", now_ms() + 10_000);
        let access = delegated_access(&holder, &account, None).await.unwrap();
        assert_eq!(access.expose(), "old");

        let account = delegated(&dir, "old", now_ms() - 1);
        let error = delegated_access(&holder, &account, None).await.unwrap_err();
        assert_eq!(
            error.message,
            "delegated account: the workstation poste is unreachable"
        );
        assert!(!error.message.contains("old"));
    }

    #[test]
    fn a_token_is_due_with_a_quarter_of_its_lifetime_left_and_its_age_is_kept() {
        let token = |expires| AccessToken {
            access: Secret::new("a"),
            expires,
            account_id: None,
        };
        let delegation = Delegation {
            received: 1_000_000,
            ..Delegation::new("anthropic", token(5_000_000), "poste")
        };
        assert!(!delegation.due(3_000_000), "half its life is left");
        assert!(!delegation.due(4_000_000), "a quarter is left");
        assert!(delegation.due(4_100_000));
        let dir = dir("received");
        let path = dir.join("d.json");
        delegation.write(&path).unwrap();
        assert_eq!(
            Delegation::read(&path).unwrap().unwrap().received,
            1_000_000
        );
        let unknown = Delegation {
            received: 0,
            ..delegation
        };
        assert!(
            !unknown.due(4_100_000),
            "without its age, only the margin counts"
        );
        assert!(unknown.due(5_000_000 - REFRESH_MARGIN_MS));
    }

    #[tokio::test]
    async fn a_pushed_token_replaces_the_one_in_use_and_keeps_the_holder() {
        let dir = dir("pushed");
        let account = delegated(&dir, "old", now_ms() + 10_000);
        let fresh = AccessToken {
            access: Secret::new("new"),
            expires: now_ms() + 3_600_000,
            account_id: None,
        };
        receive(&account, fresh).await.unwrap();
        let access = delegated_access(&Pushed, &account, None).await.unwrap();
        assert_eq!(access.expose(), "new");
        assert_eq!(account.delegation().unwrap().holder, "poste");

        let plain = dir.join("plain.json");
        std::fs::write(&plain, "{}").unwrap();
        let other = Account {
            path: plain,
            ..account
        };
        let token = AccessToken {
            access: Secret::new("x"),
            expires: 1,
            account_id: None,
        };
        assert!(receive(&other, token).await.is_err());
    }

    #[test]
    fn a_chatgpt_delegation_keeps_its_provider_and_account_id() {
        let dir = dir("chatgpt");
        let path = dir.join("auth.json");
        let token = AccessToken {
            access: Secret::new("acc"),
            expires: 42,
            account_id: Some("acct-1".into()),
        };
        Delegation::new(crate::OPENAI, token, "poste")
            .write(&path)
            .unwrap();
        let read = Delegation::read(&path).unwrap().unwrap();
        assert_eq!(read.provider, crate::OPENAI);
        assert_eq!(read.token.account_id.as_deref(), Some("acct-1"));
    }

    #[tokio::test]
    async fn without_a_push_the_host_lives_on_its_token_then_says_so() {
        let dir = dir("waiting");
        let account = delegated(&dir, "old", now_ms() + 10_000);
        let access = delegated_access(&Pushed, &account, None).await.unwrap();
        assert_eq!(access.expose(), "old");
        let account = delegated(&dir, "old", now_ms() - 1);
        assert!(delegated_access(&Pushed, &account, None).await.is_err());
    }

    #[tokio::test]
    async fn the_holder_never_hands_out_a_delegated_token_again() {
        let dir = dir("issue");
        let account = delegated(&dir, "acc", now_ms() + 3_600_000);
        let error = issue_access(&account).await.unwrap_err();
        assert!(error.message.contains("no refresh token"));
    }
}
