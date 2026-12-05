//! `tmrw auth`: the named accounts of ADR 0016. Nothing here prints a token: an account is shown
//! by its name, its store, its subscription type and what its last response said about quota.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::cli::{AuthArgs, AuthCommand, ImportSource, LoginProvider};
use tmrw_provider::{
    ANTHROPIC, Account, AccountPlan, AccountRegistry, AuthStore, GEMINI, Method, OPENAI, Quota,
    Registry, Source, TokenState, Window,
};

/// Where the registry and the stores of every source are.
pub struct Paths {
    pub registry: PathBuf,
    pub config_dir: PathBuf,
    pub tmrw_auth: PathBuf,
    pub fork_auth: PathBuf,
    pub claude_credentials: PathBuf,
    pub codex_auth: PathBuf,
    pub gemini_cli: PathBuf,
}

impl Paths {
    pub fn from_env(dirs: &tmrw_config::Dirs) -> Self {
        Self {
            registry: dirs.accounts_registry(),
            config_dir: dirs.config().to_path_buf(),
            tmrw_auth: AuthStore::default_path(),
            fork_auth: tmrw_provider::fork_auth_path(),
            claude_credentials: tmrw_provider::claude_credentials_path(),
            codex_auth: tmrw_provider::codex_auth_path(),
            gemini_cli: tmrw_provider::gemini_cli_path(),
        }
    }

    /// The stores a provider's logins are found in by default.
    fn defaults(&self, provider: &str) -> Vec<(Source, &Path, &'static str)> {
        let tmrw = (Source::Tmrw, self.tmrw_auth.as_path(), "tmrw");
        let fork = (Source::Fork, self.fork_auth.as_path(), "fork");
        match provider {
            OPENAI => vec![
                tmrw,
                fork,
                (Source::Codex, self.codex_auth.as_path(), "codex"),
            ],
            // The fork's auth.json keeps no Google login.
            GEMINI => vec![
                tmrw,
                (Source::GeminiCli, self.gemini_cli.as_path(), "gemini-cli"),
            ],
            _ => vec![
                tmrw,
                fork,
                (
                    Source::ClaudeCode,
                    self.claude_credentials.as_path(),
                    "claude-code",
                ),
            ],
        }
    }
}

const PROVIDERS: [&str; 3] = [ANTHROPIC, OPENAI, GEMINI];

/// The accounts a run tries on `provider`, from `--account`, else `tmrw.jsonc` (project, then
/// user), else the provider's default. `None` when no account is registered and none was asked
/// for: the provider then reads the sources it always read. A `tmrw.jsonc` account that belongs
/// to the other provider is not for this run.
pub fn plan(
    provider: &str,
    cli_account: Option<&str>,
    cwd: &Path,
    paths: &Paths,
) -> Result<Option<AccountPlan>, String> {
    let registry = AccountRegistry::new(&paths.registry);
    let state = registry.load().map_err(|error| error.message)?;
    let chosen = match cli_account {
        Some(name) => Some(name.to_owned()),
        None => tmrw_config::Config::load(cwd, &paths.config_dir)
            .account()
            .map_err(ToString::to_string)?
            .filter(|name| {
                state.get(provider, name).is_some()
                    || PROVIDERS
                        .iter()
                        .all(|other| state.get(other, name).is_none())
            })
            .map(str::to_owned),
    };
    let chain = state.plan(provider, chosen.as_deref())?;
    Ok(AccountPlan::new(chain, registry))
}

pub async fn run(args: AuthArgs, paths: &Paths, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let registry = AccountRegistry::new(&paths.registry);
    let flag = args.provider.map(LoginProvider::name);
    let result = match args.command {
        AuthCommand::List => list(&registry, paths, flag),
        AuthCommand::Status { account } => status(&registry, account.as_deref(), flag),
        AuthCommand::Logout { account } => {
            let provider = owner(&registry, account.as_deref(), flag);
            logout(&registry, provider, account.as_deref()).await
        }
        AuthCommand::Import {
            source,
            path,
            account,
        } => import(&registry, paths, source, path, account, flag).await,
        AuthCommand::Default { name } => {
            let provider = owner(&registry, Some(&name), flag);
            set_default(&registry, provider, &name).await
        }
        AuthCommand::Failover {
            names,
            allow_api_key,
        } => {
            let provider = owner(&registry, names.first().map(String::as_str), flag);
            set_failover(&registry, provider, &names, allow_api_key).await
        }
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

/// The providers a command covers: the one asked for, else both.
fn providers(flag: Option<&'static str>) -> Vec<&'static str> {
    flag.map_or_else(|| PROVIDERS.to_vec(), |provider| vec![provider])
}

/// The provider of an account name: the flag, else the one that has such an account, else
/// Anthropic's, which reports the unknown name.
fn owner(
    registry: &AccountRegistry,
    name: Option<&str>,
    flag: Option<&'static str>,
) -> &'static str {
    flag.unwrap_or_else(|| {
        let state = registry.load().ok();
        PROVIDERS
            .into_iter()
            .find(|provider| {
                name.zip(state.as_ref())
                    .is_some_and(|(name, state)| state.get(provider, name).is_some())
            })
            .unwrap_or(ANTHROPIC)
    })
}

fn list(
    registry: &AccountRegistry,
    paths: &Paths,
    flag: Option<&'static str>,
) -> Result<String, String> {
    let state = registry.load().map_err(|error| error.message)?;
    // Anthropic always answers; another provider only when it has something to show.
    let sections = providers(flag)
        .into_iter()
        .filter_map(|provider| {
            let (lines, found) = list_provider(&state, paths, provider);
            (flag.is_some() || provider == ANTHROPIC || found).then_some((provider, lines))
        })
        .collect::<Vec<_>>();
    let titled = sections.len() > 1;
    let lines = sections
        .into_iter()
        .flat_map(|(provider, lines)| {
            titled
                .then(|| format!("[{provider}]"))
                .into_iter()
                .chain(lines)
        })
        .collect::<Vec<_>>();
    Ok(lines.join("\n") + "\n")
}

/// What `tmrw doctor` says of the logins: the lines of `tmrw auth list` for every provider that
/// has something, and the problems: a registry that cannot be read, no provider at all (no login,
/// no `ANTHROPIC_API_KEY`, no configured `endpoints`), an account whose store lost its token. A
/// missing Anthropic login is only a note when another provider is usable.
pub fn checkup(paths: &Paths, api_key: bool, endpoints: bool) -> (Vec<String>, Vec<String>) {
    let registry = AccountRegistry::new(&paths.registry);
    let state = match registry.load() {
        Ok(state) => state,
        Err(error) => {
            return (
                Vec::new(),
                vec![format!(
                    "The accounts registry {} cannot be read: {}",
                    paths.registry.display(),
                    error.message
                )],
            );
        }
    };
    let mut lines = Vec::new();
    let mut problems = Vec::new();
    let mut anthropic = api_key;
    let mut usable = api_key || endpoints;
    for provider in PROVIDERS {
        let (provider_lines, found) = list_provider(&state, paths, provider);
        anthropic |= provider == ANTHROPIC && found;
        usable |= found;
        if provider == ANTHROPIC || found {
            lines.push(format!("[{provider}]"));
            lines.extend(provider_lines);
        }
        problems.extend(
            state
                .of(provider)
                .iter()
                .filter(|account| account.token_state() == TokenState::Missing)
                .map(|account| {
                    format!(
                        "Account '{}' has no token in {}: log in again",
                        account.name,
                        account.path.display()
                    )
                }),
        );
    }
    if api_key {
        lines.push("ANTHROPIC_API_KEY is set (used only when an account allows it)".to_owned());
    }
    if !anthropic {
        if usable {
            lines.push("No Anthropic login: another provider is set up".to_owned());
        } else {
            problems.insert(
                0,
                "No provider login found: run `tmrw login` (Claude, ChatGPT or Gemini), import \
                 Claude Code's with `tmrw auth import`, or configure an endpoint"
                    .to_owned(),
            );
        }
    }
    (lines, problems)
}

/// Whether an Anthropic account is registered or a login of a known store is found.
pub fn anthropic_found(paths: &Paths) -> bool {
    AccountRegistry::new(&paths.registry)
        .load()
        .is_ok_and(|state| list_provider(&state, paths, ANTHROPIC).1)
}

/// The lines of one provider, and whether it has an account or a login to import.
fn list_provider(state: &Registry, paths: &Paths, provider: &str) -> (Vec<String>, bool) {
    let accounts = state.of(provider);
    let mut lines = Vec::new();
    if accounts.is_empty() {
        lines.push("No account registered.".to_owned());
    } else {
        let default = state
            .default_of(provider)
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
            .get(provider)
            .filter(|order| !order.is_empty());
        lines.push(match order {
            Some(order) => format!("Failover: {}", order.join(" -> ")),
            None if accounts.len() > 1 => {
                "Failover: none declared (tmrw auth failover <name>...)".to_owned()
            }
            None => "Failover: none".to_owned(),
        });
    }
    let mut found = !accounts.is_empty();
    for (source, path, _) in paths.defaults(provider) {
        if !registered(state, provider, source, path) && has_login(provider, source, path) {
            found = true;
            lines.push(format!(
                "Found, not imported: {} ({}); run `tmrw auth import --source {}`",
                source.label(),
                path.display(),
                source.label()
            ));
        }
    }
    (lines, found)
}

fn status(
    registry: &AccountRegistry,
    only: Option<&str>,
    flag: Option<&'static str>,
) -> Result<String, String> {
    let state = registry.load().map_err(|error| error.message)?;
    let accounts = match only {
        Some(name) => {
            let provider = owner(registry, only, flag);
            vec![
                state
                    .get(provider, name)
                    .ok_or_else(|| unknown(&state, provider, name))?,
            ]
        }
        None => providers(flag)
            .into_iter()
            .flat_map(|provider| state.of(provider))
            .collect(),
    };
    if accounts.is_empty() {
        return Ok("No account registered.\n".to_owned());
    }
    let now = now_secs();
    let blocks = accounts.iter().map(|account| {
        let default = state
            .default_of(&account.provider)
            .map(|account| account.name.as_str());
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

async fn logout(
    registry: &AccountRegistry,
    provider: &str,
    account: Option<&str>,
) -> Result<String, String> {
    let state = registry.load().map_err(|error| error.message)?;
    let name = match (account, state.of(provider).as_slice()) {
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
    let done = tmrw_provider::logout_account(registry, provider, &name)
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
    flag: Option<&'static str>,
) -> Result<String, String> {
    let wanted = match source {
        Some(source) => {
            let provider = match source {
                ImportSource::Codex => OPENAI,
                ImportSource::GeminiCli => GEMINI,
                ImportSource::ClaudeCode => ANTHROPIC,
                ImportSource::Tmrw | ImportSource::Fork => flag.unwrap_or(ANTHROPIC),
            };
            if flag.is_some_and(|flag| flag != provider) {
                return Err(format!(
                    "the {} source holds {provider} logins: pass --provider {provider}",
                    explicit_label(source)
                ));
            }
            let (source, path, name) = explicit(paths, source, path, account);
            vec![(provider, source, path, name)]
        }
        None => providers(flag)
            .into_iter()
            .flat_map(|provider| {
                paths
                    .defaults(provider)
                    .into_iter()
                    .filter(move |(source, path, _)| has_login(provider, *source, path))
                    .map(move |(source, path, name)| {
                        (provider, source, path.to_owned(), name.to_owned())
                    })
            })
            .collect(),
    };
    if wanted.is_empty() {
        return Err("no login found in tmrw's, the fork's, Claude Code's, Codex's or Gemini CLI's default place; pass --source and --path".into());
    }
    let mut lines = Vec::new();
    for (provider, source, path, name) in &wanted {
        let imported = tmrw_provider::import_account(registry, provider, *source, path, name)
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
    for provider in providers(flag) {
        if wanted.iter().any(|(wanted, ..)| *wanted == provider)
            && state.of(provider).len() > 1
            && state.failover.get(provider).is_none_or(Vec::is_empty)
        {
            lines.push(match provider == ANTHROPIC {
                true => "Several accounts and no failover order: declare it with `tmrw auth failover <name>...`.".to_owned(),
                false => format!("Several {provider} accounts and no failover order: declare it with `tmrw auth failover --provider {provider} <name>...`."),
            });
        }
    }
    Ok(lines.join("\n") + "\n")
}

fn explicit_label(source: ImportSource) -> &'static str {
    match source {
        ImportSource::Tmrw => "tmrw",
        ImportSource::Fork => "fork",
        ImportSource::ClaudeCode => "claude-code",
        ImportSource::Codex => "codex",
        ImportSource::GeminiCli => "gemini-cli",
    }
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
        ImportSource::Codex => (Source::Codex, &paths.codex_auth, "codex"),
        ImportSource::GeminiCli => (Source::GeminiCli, &paths.gemini_cli, "gemini-cli"),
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

async fn set_default(
    registry: &AccountRegistry,
    provider: &str,
    name: &str,
) -> Result<String, String> {
    registry
        .update(|state| state.set_default(provider, name))
        .await
        .map_err(|error| error.message)?;
    Ok(format!("'{name}' is now the default account.\n"))
}

async fn set_failover(
    registry: &AccountRegistry,
    provider: &str,
    names: &[String],
    allow_api_key: bool,
) -> Result<String, String> {
    registry
        .update(|state| state.set_failover(provider, names, allow_api_key))
        .await
        .map_err(|error| error.message)?;
    Ok(format!(
        "When an account's quota window is exhausted, a request moves on to: {}.\n",
        names.join(" -> ")
    ))
}

fn unknown(state: &Registry, provider: &str, name: &str) -> String {
    let known = state
        .of(provider)
        .iter()
        .map(|account| account.name.as_str())
        .collect::<Vec<_>>();
    format!(
        "no {provider} account named '{name}' (known: {})",
        known.join(", ")
    )
}

fn registered(state: &Registry, provider: &str, source: Source, path: &Path) -> bool {
    state
        .of(provider)
        .iter()
        .any(|account| account.source == source && account.path == path)
}

/// Whether the store holds a login (or an API key, for tmrw's own).
fn has_login(provider: &str, source: Source, path: &Path) -> bool {
    let probe = Account {
        provider: provider.into(),
        name: String::new(),
        method: Method::Oauth,
        source,
        path: path.into(),
        quota: None,
    };
    probe.token_state() != TokenState::Missing
        || (source == Source::Tmrw
            && AuthStore::for_provider(path, provider)
                .load()
                .ok()
                .flatten()
                .is_some())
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

/// What Plan B offers when the Anthropic subscription is refused: an API-key account if one is
/// registered, and the providers other than Anthropic that have an account, with the room of
/// their tightest window.
pub fn plan_b_choices(registry: &Path) -> tmrw_core::Choices {
    let Ok(registry) = AccountRegistry::new(registry).load() else {
        return tmrw_core::Choices::default();
    };
    let api_key = registry
        .of(ANTHROPIC)
        .iter()
        .any(|account| account.method == Method::ApiKey);
    let mut providers: Vec<tmrw_core::ProviderChoice> = Vec::new();
    for account in registry.accounts.iter().filter(|a| a.provider != ANTHROPIC) {
        let used = account.quota.as_ref().map(|quota| {
            let used = [&quota.five_hour, &quota.seven_day]
                .into_iter()
                .flatten()
                .map(|window| window.utilization)
                .fold(0.0, f64::max);
            (used * 100.0).round().clamp(0.0, 100.0) as u8
        });
        match providers.iter_mut().find(|p| p.name == account.provider) {
            Some(known) => {
                known.used_pct = known
                    .used_pct
                    .zip(used)
                    .map(|(a, b)| a.min(b))
                    .or(known.used_pct.or(used))
            }
            None => providers.push(tmrw_core::ProviderChoice {
                name: account.provider.clone(),
                used_pct: used,
            }),
        }
    }
    tmrw_core::Choices { api_key, providers }
}
