//! `tmrw auth`: the named accounts of ADR 0016. Nothing here prints a token: an account is shown
//! by its name, its store, its subscription type and what its last response said about quota.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::cli::{AuthCommand, ImportSource};
use tmrw_provider::{
    ANTHROPIC, Account, AccountPlan, AccountRegistry, AuthStore, Method, Quota, Registry, Source,
    TokenState, Window,
};

/// Where the registry and the stores of every source are.
pub struct Paths {
    pub registry: PathBuf,
    pub config_dir: PathBuf,
    pub tmrw_auth: PathBuf,
    pub fork_auth: PathBuf,
    pub claude_credentials: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        Self {
            registry: tmrw_config::accounts_path(),
            config_dir: tmrw_config::config_dir(),
            tmrw_auth: AuthStore::default_path(),
            fork_auth: tmrw_provider::fork_auth_path(),
            claude_credentials: tmrw_provider::claude_credentials_path(),
        }
    }

    fn defaults(&self) -> [(Source, &Path, &'static str); 3] {
        [
            (Source::Tmrw, &self.tmrw_auth, "tmrw"),
            (Source::Fork, &self.fork_auth, "fork"),
            (Source::ClaudeCode, &self.claude_credentials, "claude-code"),
        ]
    }
}

/// The accounts a run tries, from `--account`, else `tmrw.jsonc` (project, then user), else the
/// provider's default. `None` when no account is registered and none was asked for: the provider
/// then reads the sources it always read.
pub fn plan(
    cli_account: Option<&str>,
    cwd: &Path,
    paths: &Paths,
) -> Result<Option<AccountPlan>, String> {
    let chosen = match cli_account {
        Some(name) => Some(name.to_owned()),
        None => tmrw_config::account(cwd, &paths.config_dir)?,
    };
    let registry = AccountRegistry::new(&paths.registry);
    let chain = registry
        .load()
        .map_err(|error| error.message)?
        .plan(ANTHROPIC, chosen.as_deref())?;
    Ok(AccountPlan::new(chain, registry))
}

pub async fn run(
    command: AuthCommand,
    paths: &Paths,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let registry = AccountRegistry::new(&paths.registry);
    let result = match command {
        AuthCommand::List => list(&registry, paths),
        AuthCommand::Status { account } => status(&registry, account.as_deref()),
        AuthCommand::Logout { account } => logout(&registry, account.as_deref()).await,
        AuthCommand::Import {
            source,
            path,
            account,
        } => import(&registry, paths, source, path, account).await,
        AuthCommand::Default { name } => set_default(&registry, &name).await,
        AuthCommand::Failover {
            names,
            allow_api_key,
        } => set_failover(&registry, &names, allow_api_key).await,
    };
    match result {
        Ok(text) => {
            let _ = out.write_all(text.as_bytes());
            0
        }
        Err(message) => {
            let _ = writeln!(err, "Error: {message}");
            1
        }
    }
}

fn list(registry: &AccountRegistry, paths: &Paths) -> Result<String, String> {
    let state = registry.load().map_err(|error| error.message)?;
    let accounts = state.of(ANTHROPIC);
    let mut lines = Vec::new();
    if accounts.is_empty() {
        lines.push("No account registered.".to_owned());
    } else {
        let default = state
            .default_of(ANTHROPIC)
            .map(|account| account.name.as_str());
        let width = accounts
            .iter()
            .map(|account| account.name.len())
            .max()
            .unwrap_or(0);
        for account in &accounts {
            lines.push(format!(
                "{} {:<width$}  {:<11}  {:<28}  {:<22}  {}",
                if Some(account.name.as_str()) == default {
                    "*"
                } else {
                    " "
                },
                account.name,
                account.source.label(),
                subscription(account),
                token(account),
                quota_summary(account.quota.as_ref(), now_secs()),
            ));
        }
        let order = state
            .failover
            .get(ANTHROPIC)
            .filter(|order| !order.is_empty());
        lines.push(match order {
            Some(order) => format!("Failover: {}", order.join(" -> ")),
            None if accounts.len() > 1 => {
                "Failover: none declared (tmrw auth failover <name>...)".to_owned()
            }
            None => "Failover: none".to_owned(),
        });
    }
    for (source, path, _) in paths.defaults() {
        if !registered(&state, source, path) && has_login(source, path) {
            lines.push(format!(
                "Found, not imported: {} ({}); run `tmrw auth import --source {}`",
                source.label(),
                path.display(),
                source.label()
            ));
        }
    }
    Ok(lines.join("\n") + "\n")
}

fn status(registry: &AccountRegistry, only: Option<&str>) -> Result<String, String> {
    let state = registry.load().map_err(|error| error.message)?;
    let accounts = match only {
        Some(name) => vec![
            state
                .get(ANTHROPIC, name)
                .ok_or_else(|| unknown(&state, name))?,
        ],
        None => state.of(ANTHROPIC),
    };
    if accounts.is_empty() {
        return Ok("No account registered.\n".to_owned());
    }
    let default = state
        .default_of(ANTHROPIC)
        .map(|account| account.name.as_str());
    let now = now_secs();
    let blocks = accounts.iter().map(|account| {
        let mut lines = vec![format!(
            "{}{}",
            account.name,
            if Some(account.name.as_str()) == default {
                " (default)"
            } else {
                ""
            }
        )];
        lines.push(format!("  provider: {}", account.provider));
        lines.push(format!(
            "  method: {}",
            match account.method {
                Method::Oauth => "subscription (OAuth)",
                Method::ApiKey => "API key (bills per token)",
            }
        ));
        lines.push(format!("  subscription: {}", subscription(account)));
        lines.push(format!(
            "  store: {} {}",
            account.source.label(),
            account.path.display()
        ));
        lines.push(format!("  token: {}", token(account)));
        lines.push(format!(
            "  quota: {}",
            quota_summary(account.quota.as_ref(), now)
        ));
        lines.join("\n")
    });
    Ok(blocks.collect::<Vec<_>>().join("\n\n") + "\n")
}

async fn logout(registry: &AccountRegistry, account: Option<&str>) -> Result<String, String> {
    let state = registry.load().map_err(|error| error.message)?;
    let name = match (account, state.of(ANTHROPIC).as_slice()) {
        (Some(name), _) => name.to_owned(),
        (None, [only]) => only.name.clone(),
        (None, []) => return Err("no account is registered".into()),
        (None, many) => {
            let names = many
                .iter()
                .map(|account| account.name.as_str())
                .collect::<Vec<_>>();
            return Err(format!(
                "several accounts: pass --account <{}>",
                names.join("|")
            ));
        }
    };
    let done = tmrw_provider::logout(registry, &name)
        .await
        .map_err(|error| error.message)?;
    Ok(match done.tokens_removed {
        true => format!("Logged out '{name}': its tokens are deleted.\n"),
        false => format!(
            "Forgot '{name}'. Its tokens stay in {} ({}): tmrw never deletes a login it did not make.\n",
            done.account.path.display(),
            done.account.source.label()
        ),
    })
}

async fn import(
    registry: &AccountRegistry,
    paths: &Paths,
    source: Option<ImportSource>,
    path: Option<PathBuf>,
    account: Option<String>,
) -> Result<String, String> {
    let wanted = match source {
        Some(source) => vec![explicit(paths, source, path, account)],
        None => paths
            .defaults()
            .into_iter()
            .filter(|(source, path, _)| has_login(*source, path))
            .map(|(source, path, name)| (source, path.to_owned(), name.to_owned()))
            .collect(),
    };
    if wanted.is_empty() {
        return Err("no login found in tmrw's, the fork's or Claude Code's default place; pass --source and --path".into());
    }
    let mut lines = Vec::new();
    for (source, path, name) in wanted {
        let imported = tmrw_provider::import(registry, source, &path, &name)
            .await
            .map_err(|error| error.message)?;
        lines.push(match imported.added {
            true => format!(
                "Imported '{}' from {} ({}), {}.",
                imported.account.name,
                source.label(),
                path.display(),
                subscription(&imported.account)
            ),
            false => format!(
                "Already registered as '{}' ({}).",
                imported.account.name,
                path.display()
            ),
        });
        if let Some(other) = imported.same_login {
            lines.push(format!(
                "Warning: '{}' holds the same login as '{other}': they are one subscription, so a quota failover between them cannot help.",
                imported.account.name
            ));
        }
    }
    let state = registry.load().map_err(|error| error.message)?;
    if state.of(ANTHROPIC).len() > 1 && state.failover.get(ANTHROPIC).is_none_or(Vec::is_empty) {
        lines.push("Several accounts and no failover order: declare it with `tmrw auth failover <name>...`.".to_owned());
    }
    Ok(lines.join("\n") + "\n")
}

/// `--source` with its `--path` and `--account`: the defaults of the source fill what is missing.
/// A Claude Code path may be the config directory, as `CLAUDE_CONFIG_DIR` is.
fn explicit(
    paths: &Paths,
    source: ImportSource,
    path: Option<PathBuf>,
    account: Option<String>,
) -> (Source, PathBuf, String) {
    let (source, default_path, default_name) = match source {
        ImportSource::Tmrw => (Source::Tmrw, &paths.tmrw_auth, "tmrw"),
        ImportSource::Fork => (Source::Fork, &paths.fork_auth, "fork"),
        ImportSource::ClaudeCode => (Source::ClaudeCode, &paths.claude_credentials, "claude-code"),
    };
    let path = match (source, path) {
        (_, None) => default_path.clone(),
        (Source::ClaudeCode, Some(dir)) if dir.is_dir() => dir.join(".credentials.json"),
        (_, Some(path)) => path,
    };
    // Only a Claude Code store has a directory of its own to name it by.
    let name = account.unwrap_or_else(|| match (source, path == *default_path) {
        (Source::ClaudeCode, false) => name_from(&path, default_name),
        _ => default_name.to_owned(),
    });
    (source, path, name)
}

/// The directory name of the store, as an account name: `~/.config/syacode-claude` gives
/// `syacode-claude`.
fn name_from(path: &Path, fallback: &str) -> String {
    let dir = match path
        .file_name()
        .is_some_and(|name| name == ".credentials.json")
    {
        true => path.parent(),
        false => Some(path),
    };
    let name = dir
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .trim_start_matches('.')
        .to_lowercase()
        .chars()
        .map(
            |ch| match ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                true => ch,
                false => '-',
            },
        )
        .take(32)
        .collect::<String>();
    match name.trim_start_matches('-').is_empty() {
        true => fallback.to_owned(),
        false => name.trim_start_matches('-').to_owned(),
    }
}

async fn set_default(registry: &AccountRegistry, name: &str) -> Result<String, String> {
    registry
        .update(|state| state.set_default(ANTHROPIC, name))
        .await
        .map_err(|error| error.message)?;
    Ok(format!("'{name}' is now the default account.\n"))
}

async fn set_failover(
    registry: &AccountRegistry,
    names: &[String],
    allow_api_key: bool,
) -> Result<String, String> {
    registry
        .update(|state| state.set_failover(ANTHROPIC, names, allow_api_key))
        .await
        .map_err(|error| error.message)?;
    Ok(format!(
        "When an account's quota window is exhausted, a request moves on to: {}.\n",
        names.join(" -> ")
    ))
}

fn unknown(state: &Registry, name: &str) -> String {
    let known = state
        .of(ANTHROPIC)
        .iter()
        .map(|account| account.name.as_str())
        .collect::<Vec<_>>();
    format!(
        "no {ANTHROPIC} account named '{name}' (known: {})",
        known.join(", ")
    )
}

fn registered(state: &Registry, source: Source, path: &Path) -> bool {
    state
        .of(ANTHROPIC)
        .iter()
        .any(|account| account.source == source && account.path == path)
}

/// Whether the store holds a login (or an API key, for tmrw's own).
fn has_login(source: Source, path: &Path) -> bool {
    let probe = Account {
        provider: ANTHROPIC.into(),
        name: String::new(),
        method: Method::Oauth,
        source,
        path: path.into(),
        quota: None,
    };
    probe.token_state() != TokenState::Missing
        || (source == Source::Tmrw && AuthStore::new(path).load().ok().flatten().is_some())
}

fn subscription(account: &Account) -> String {
    match account.method {
        Method::ApiKey => "API key".to_owned(),
        Method::Oauth => account
            .subscription()
            .unwrap_or_else(|| "unknown".to_owned()),
    }
}

fn token(account: &Account) -> String {
    let now = now_secs();
    match account.token_state() {
        TokenState::Valid(expires) => {
            format!("valid, {}", span(expires / 1000, now, "expires in "))
        }
        TokenState::Expired(_) => "expired, refreshed on use".to_owned(),
        TokenState::ApiKey => "key stored".to_owned(),
        TokenState::Missing => "missing".to_owned(),
    }
}

/// `allowed; 5h 42% (resets in 2h14), 7d 10% (resets in 3d); seen 4m ago`
fn quota_summary(quota: Option<&Quota>, now: u64) -> String {
    let Some(quota) = quota else {
        return "not seen yet".to_owned();
    };
    let window = |label: &str, window: &Option<Window>| {
        window.as_ref().map(|window| {
            let reset = window.reset.map_or(String::new(), |reset| {
                format!(" ({})", span(reset, now, "resets in "))
            });
            format!("{label} {:.0}%{reset}", window.utilization * 100.0)
        })
    };
    let windows = [
        window("5h", &quota.five_hour),
        window("7d", &quota.seven_day),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    let seen = format!("seen {} ago", span(now, quota.updated_at / 1000, ""));
    match windows.is_empty() {
        true => format!("{}; {seen}", quota.status),
        false => format!("{}; {}; {seen}", quota.status, windows.join(", ")),
    }
}

/// The time from `from` to `to` (Unix seconds) as `2h14`, `3d`, `5m`, behind `label`. A moment
/// already past reads `0m`.
fn span(to: u64, from: u64, label: &str) -> String {
    let secs = to.saturating_sub(from);
    let text = match secs {
        0..=59 => {
            return if label.is_empty() {
                "0m".to_owned()
            } else {
                format!("{label}0m")
            };
        }
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h{:02}", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d", secs / 86_400),
    };
    format!("{label}{text}")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
