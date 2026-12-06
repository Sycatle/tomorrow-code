//! The accounts of the Vue: the registry of `tmrw auth`, each account with the windows of its last
//! quota seen, and `SwitchAccount`, which makes another account the default of its provider.

use std::path::Path;

use serde_json::{Value, json};

use tmrw_provider::{AccountRegistry, Method, Registry};
use tmrw_web_types::{Account, Usage};

use super::protocol::{REFUSED, RpcError};

/// The accounts of the registry at `path`, the default of each provider first; none when it
/// cannot be read.
pub(super) fn listed(path: &Path) -> Vec<Account> {
    let Ok(registry) = AccountRegistry::new(path).load() else {
        return Vec::new();
    };
    let mut accounts: Vec<(bool, Account)> = registry
        .accounts
        .iter()
        .map(|account| {
            let default = registry.default.get(&account.provider) == Some(&account.name);
            (default, view(account))
        })
        .collect();
    accounts.sort_by_key(|(default, _)| !default);
    accounts.into_iter().map(|(_, account)| account).collect()
}

/// Whether a provider moves on to another account when the window of one is exhausted.
pub(super) fn switches(path: &Path) -> bool {
    AccountRegistry::new(path)
        .load()
        .is_ok_and(|registry: Registry| registry.failover.values().any(|order| order.len() > 1))
}

/// `SetAutoSwitch`: on, each provider moves on through its subscription accounts, the default
/// first; off, through none.
pub(super) async fn set_auto_switch(path: &Path, on: bool) -> Result<(), String> {
    AccountRegistry::new(path)
        .update(|registry| {
            let providers: Vec<String> = registry
                .accounts
                .iter()
                .map(|account| account.provider.clone())
                .collect();
            for provider in providers {
                let mut names: Vec<String> = registry
                    .of(&provider)
                    .into_iter()
                    .filter(|account| account.method == Method::Oauth)
                    .map(|account| account.name.clone())
                    .collect();
                if let Some(default) = registry.default.get(&provider) {
                    names.sort_by_key(|name| name != default);
                }
                if !on {
                    names.truncate(1);
                }
                registry.set_failover(&provider, &names, false)?;
            }
            Ok(())
        })
        .await
        .map_err(|error| error.to_string())
}

/// `SwitchAccount`: `to` (an id of [`listed`]) becomes the default account of its provider.
pub(super) async fn switch(path: &Path, to: &str) -> Result<(), String> {
    let (provider, name) = to
        .split_once('/')
        .ok_or_else(|| format!("{to} is not an account"))?;
    AccountRegistry::new(path)
        .update(|registry| registry.set_default(provider, name))
        .await
        .map_err(|error| error.to_string())
}

fn view(account: &tmrw_provider::Account) -> Account {
    let percent = |window: Option<&tmrw_provider::Window>| {
        window.map_or(0, |window| {
            (window.utilization * 100.0).round().clamp(0.0, 100.0) as u8
        })
    };
    let reset = |window: Option<&tmrw_provider::Window>| {
        window
            .and_then(|window| window.reset)
            .and_then(|reset| i64::try_from(reset).ok())
            .unwrap_or(0)
    };
    let (plan, usage) = match account.method {
        Method::Oauth => {
            let quota = account.quota.as_ref();
            let five = quota.and_then(|quota| quota.five_hour.as_ref());
            let seven = quota.and_then(|quota| quota.seven_day.as_ref());
            (
                "Abonnement",
                Usage::Subscription {
                    window_5h: percent(five),
                    window_5h_resets_at: reset(five),
                    window_7d: percent(seven),
                    window_7d_resets_at: reset(seven),
                },
            )
        }
        Method::ApiKey => (
            "API",
            Usage::Api {
                spent_cents: 0,
                budget_cents: 0,
            },
        ),
    };
    Account {
        id: format!("{}/{}", account.provider, account.name),
        name: account.name.clone(),
        provider: account.provider.clone(),
        plan: plan.to_owned(),
        usage,
    }
}

/// `account.token`, asked by a host over the SSH bridge for a delegated account: the access
/// token of the login held here, renewed under its lock when it nears its expiry. Never the
/// refresh token; no token reaches the log nor an error.
pub(super) async fn issue(path: &Path, params: &Value) -> Result<Value, RpcError> {
    let field = |name: &str| params[name].as_str().unwrap_or_default();
    let (provider, name) = (field("provider"), field("name"));
    let registry = AccountRegistry::new(path)
        .load()
        .map_err(|error| RpcError::new(REFUSED, error.message))?;
    let account = registry
        .get(provider, name)
        .ok_or_else(|| RpcError::new(REFUSED, format!("no account {provider}/{name} here")))?;
    let token = tmrw_provider::issue_access(account)
        .await
        .map_err(|error| RpcError::new(REFUSED, error.message))?;
    Ok(json!({ "access": token.access, "expires": token.expires }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_host_gets_the_access_token_and_never_the_refresh_token() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("work.json");
        std::fs::write(
            &tokens,
            r#"{"anthropic": {"type": "oauth", "access": "acc", "refresh": "ref",
                              "expires": 4102444800000}}"#,
        )
        .unwrap();
        let path = dir.path().join("accounts.json");
        std::fs::write(
            &path,
            format!(
                r#"{{"version": 1, "accounts": [{{"provider": "anthropic", "name": "work",
                     "method": "oauth", "source": "tmrw", "path": {:?}}}]}}"#,
                tokens
            ),
        )
        .unwrap();
        let params = json!({ "provider": "anthropic", "name": "work" });
        let answer = issue(&path, &params).await.unwrap();
        assert_eq!(
            answer,
            json!({ "access": "acc", "expires": 4_102_444_800_000_u64 })
        );
        let absent = json!({ "provider": "anthropic", "name": "other" });
        assert!(issue(&path, &absent).await.is_err());
    }

    #[tokio::test]
    async fn the_default_account_comes_first_and_a_switch_changes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts.json");
        std::fs::write(
            &path,
            r#"{"version": 1, "default": {"anthropic": "perso"},
                "failover": {"anthropic": ["perso", "pro"]},
                "accounts": [
                  {"provider": "anthropic", "name": "pro", "method": "oauth", "source": "tmrw",
                   "path": "/x/pro.json"},
                  {"provider": "anthropic", "name": "perso", "method": "oauth", "source": "tmrw",
                   "path": "/x/perso.json",
                   "quota": {"updated_at": 1, "status": "allowed",
                             "five_hour": {"utilization": 0.42, "reset": 1800000000}}}
                ]}"#,
        )
        .unwrap();

        let accounts = listed(&path);
        assert_eq!(accounts[0].id, "anthropic/perso");
        assert_eq!(
            accounts[0].usage,
            Usage::Subscription {
                window_5h: 42,
                window_5h_resets_at: 1_800_000_000,
                window_7d: 0,
                window_7d_resets_at: 0,
            }
        );
        assert!(switches(&path));

        set_auto_switch(&path, false).await.unwrap();
        assert!(!switches(&path));
        set_auto_switch(&path, true).await.unwrap();
        assert!(switches(&path));

        switch(&path, "anthropic/pro").await.unwrap();
        assert_eq!(listed(&path)[0].id, "anthropic/pro");
        assert!(switch(&path, "anthropic/absent").await.is_err());
    }
}
