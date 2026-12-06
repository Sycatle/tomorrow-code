mod common;

use common::{
    FAR, Reply, TempDir, TestServer, collect, config, endpoints, fixture, mode, write_json,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tmrw_provider::{
    ANTHROPIC, Account, AccountPlan, AccountRegistry, AnthropicProvider, ErrorKind, Method, Source,
    StreamEvent, import, is_valid_name, login_account, login_account_api_key, logout,
};

const TOOLS_SSE: &str = include_str!("fixtures/message_tools.sse");
const TOKEN_REPLY: &str =
    r#"{"access_token":"new-access","refresh_token":"new-refresh","expires_in":3600}"#;

/// What a subscription response says when the 5 h window is used up.
const REJECTED: [(&str, &str); 7] = [
    ("anthropic-ratelimit-unified-status", "rejected"),
    ("anthropic-ratelimit-unified-5h-status", "rejected"),
    ("anthropic-ratelimit-unified-5h-utilization", "1.0"),
    ("anthropic-ratelimit-unified-5h-reset", "4102444800"),
    ("anthropic-ratelimit-unified-7d-status", "allowed"),
    ("anthropic-ratelimit-unified-7d-utilization", "0.31"),
    (
        "anthropic-ratelimit-unified-representative-claim",
        "five_hour",
    ),
];

const ALLOWED: [(&str, &str); 6] = [
    ("anthropic-ratelimit-unified-status", "allowed"),
    ("anthropic-ratelimit-unified-5h-status", "allowed"),
    ("anthropic-ratelimit-unified-5h-utilization", "0.12"),
    ("anthropic-ratelimit-unified-5h-reset", "4102444800"),
    ("anthropic-ratelimit-unified-7d-utilization", "0.4"),
    (
        "anthropic-ratelimit-unified-representative-claim",
        "five_hour",
    ),
];

fn quota_429() -> Reply {
    Reply::api_error(
        429,
        "rate_limit_error",
        "This request would exceed your account's rate limit.",
    )
    .with_headers(&REJECTED)
}

/// A fork-layout store: the fork's `auth.json` fixture with this login.
fn fork_store(path: &Path, access: &str, refresh: &str, expires: u64) -> Account {
    let mut file = fixture("fork_auth.json");
    file["anthropic"]["access"] = access.into();
    file["anthropic"]["refresh"] = refresh.into();
    file["anthropic"]["expires"] = expires.into();
    write_json(path, &file, 0o600);
    account(Source::Fork, path)
}

fn claude_store(dir: &Path, access: &str, refresh: &str, expires: u64) -> Account {
    let mut file = fixture("claude_credentials.json");
    file["claudeAiOauth"]["accessToken"] = access.into();
    file["claudeAiOauth"]["refreshToken"] = refresh.into();
    file["claudeAiOauth"]["expiresAt"] = expires.into();
    let path = dir.join(".credentials.json");
    write_json(&path, &file, 0o600);
    account(Source::ClaudeCode, &path)
}

fn account(source: Source, path: &Path) -> Account {
    Account {
        provider: ANTHROPIC.into(),
        name: String::new(),
        method: Method::Oauth,
        source,
        path: path.into(),
        quota: None,
    }
}

fn named(name: &str, account: Account) -> Account {
    Account {
        name: name.into(),
        ..account
    }
}

fn registry(dir: &TempDir) -> AccountRegistry {
    AccountRegistry::new(dir.join("config/accounts.json"))
}

/// A provider on `server` with the accounts in the registry; the first is the selected one and
/// the others follow in the failover order.
async fn provider(
    server: &TestServer,
    dir: &TempDir,
    registry: &AccountRegistry,
    accounts: &[Account],
) -> AnthropicProvider {
    let mut config = config(server, dir);
    registry
        .update(|known| {
            accounts
                .iter()
                .for_each(|account| known.upsert(account.clone()));
            Ok(())
        })
        .await
        .unwrap();
    config.accounts = AccountPlan::new(accounts.to_vec(), registry.clone());
    AnthropicProvider::with_config(config)
}

async fn try_login(
    server: &TestServer,
    registry: &AccountRegistry,
    accounts: &Path,
    name: &str,
) -> Result<Account, tmrw_provider::ProviderError> {
    login_account(
        &reqwest::Client::new(),
        &endpoints(server),
        registry,
        accounts,
        name,
        |_| Ok(String::new()),
    )
    .await
}

fn read(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn token_dirs(dir: &TempDir) -> (PathBuf, PathBuf) {
    (dir.join("a/auth.json"), dir.join("b"))
}

#[tokio::test]
async fn named_logins_are_registered_with_their_own_stores_and_no_secret_in_the_registry() {
    let server = TestServer::start(vec![
        Reply::json(200, TOKEN_REPLY),
        Reply::json(200, TOKEN_REPLY),
    ])
    .await;
    let dir = TempDir::new();
    let registry = registry(&dir);
    let accounts = dir.join("data/tmrw/accounts");

    for name in ["ultra", "max"] {
        login_account(
            &reqwest::Client::new(),
            &endpoints(&server),
            &registry,
            &accounts,
            name,
            |url| {
                let state = url.split("state=").nth(1).unwrap().to_owned();
                Ok(format!("pasted-code#{state}"))
            },
        )
        .await
        .unwrap();
    }

    let known = registry.load().unwrap();
    assert_eq!(
        known
            .accounts
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["ultra", "max"]
    );
    assert_eq!(known.default[ANTHROPIC], "ultra");
    assert!(known.accounts.iter().all(|a| a.source == Source::Tmrw));
    for name in ["ultra", "max"] {
        let store = accounts.join(format!("anthropic/{name}.json"));
        assert_eq!(mode(&store), 0o600);
        assert_eq!(read(&store)["anthropic"]["access"], "new-access");
    }
    assert_eq!(mode(registry.path()), 0o600);
    let text = std::fs::read_to_string(registry.path()).unwrap();
    assert!(
        !text.contains("new-access") && !text.contains("new-refresh"),
        "{text}"
    );
}

#[tokio::test]
async fn a_login_refuses_bad_names_and_names_taken_by_an_import() {
    let dir = TempDir::new();
    let registry = registry(&dir);
    let accounts = dir.join("data/accounts");
    let server = TestServer::start(vec![]).await;
    for bad in ["../x", "Max", "", "-a", "a b", &"x".repeat(33)] {
        assert!(!is_valid_name(bad), "{bad}");
        assert!(
            try_login(&server, &registry, &accounts, bad).await.is_err(),
            "{bad}"
        );
    }
    assert!(server.requests().is_empty());

    let fork = fork_store(&dir.join("fork/auth.json"), "a", "r", FAR);
    import(&registry, Source::Fork, &fork.path, "fork")
        .await
        .unwrap();
    let error = try_login(&server, &registry, &accounts, "fork")
        .await
        .unwrap_err();
    assert!(
        error.message.contains("imported from fork"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn an_api_key_login_is_an_api_key_account() {
    let dir = TempDir::new();
    let registry = registry(&dir);

    let created = login_account_api_key(&registry, &dir.join("accounts"), "billed", || {
        Ok("sk-ant-api03-KEY\n".into())
    })
    .await
    .unwrap();

    assert_eq!(created.method, Method::ApiKey);
    assert_eq!(mode(&created.path), 0o600);
    assert_eq!(read(&created.path)["anthropic"]["key"], "sk-ant-api03-KEY");
    assert!(
        !std::fs::read_to_string(registry.path())
            .unwrap()
            .contains("KEY")
    );
}

#[tokio::test]
async fn imports_keep_their_tokens_in_place_and_a_refresh_rewrites_the_origin() {
    let server =
        TestServer::start(vec![Reply::json(200, TOKEN_REPLY), Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let registry = registry(&dir);
    let (fork_path, claude_dir) = token_dirs(&dir);
    let fork = fork_store(&fork_path, "old-access", "old-refresh", 0);
    // Any CLAUDE_CONFIG_DIR is a valid source.
    let claude = claude_store(&claude_dir, "claude-access", "claude-refresh", FAR);
    let claude_before = std::fs::read(&claude.path).unwrap();

    let first = import(&registry, Source::Fork, &fork.path, "fork")
        .await
        .unwrap();
    let second = import(&registry, Source::ClaudeCode, &claude.path, "other-dir")
        .await
        .unwrap();
    let again = import(&registry, Source::Fork, &fork.path, "fork")
        .await
        .unwrap();

    assert!(first.added && second.added && !again.added);
    assert_eq!(
        second.account.subscription().as_deref(),
        Some("max (default_claude_max_5x)")
    );
    assert_eq!(first.account.subscription(), None);
    let text = std::fs::read_to_string(registry.path()).unwrap();
    assert!(
        !text.contains("old-refresh") && !text.contains("claude-refresh"),
        "{text}"
    );

    let provider = provider(
        &server,
        &dir,
        &registry,
        std::slice::from_ref(&first.account),
    )
    .await;
    let events = collect(&provider).await;

    assert!(matches!(
        events.last().unwrap(),
        Ok(StreamEvent::MessageDone { .. })
    ));
    let sent = server.requests();
    assert_eq!(sent[0].path, "/oauth/token");
    assert_eq!(sent[1].headers["authorization"], "Bearer new-access");
    assert_eq!(read(&fork.path)["anthropic"]["refresh"], "new-refresh");
    assert_eq!(
        read(&fork.path)["openai"],
        fixture("fork_auth.json")["openai"]
    );
    assert_eq!(std::fs::read(&claude.path).unwrap(), claude_before);
}

#[tokio::test]
async fn an_import_says_when_two_stores_hold_the_same_login() {
    let dir = TempDir::new();
    let registry = registry(&dir);
    let one = fork_store(&dir.join("one/auth.json"), "a1", "shared-refresh", FAR);
    let two = claude_store(&dir.join("two"), "a2", "shared-refresh", FAR);
    let three = claude_store(&dir.join("three"), "a3", "own-refresh", FAR);

    import(&registry, Source::Fork, &one.path, "one")
        .await
        .unwrap();
    let same = import(&registry, Source::ClaudeCode, &two.path, "two")
        .await
        .unwrap();
    let other = import(&registry, Source::ClaudeCode, &three.path, "three")
        .await
        .unwrap();

    assert_eq!(same.same_login.as_deref(), Some("one"));
    assert_eq!(other.same_login, None);
    let error = import(&registry, Source::Fork, &dir.join("none.json"), "none")
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Auth);
}

#[tokio::test]
async fn logout_deletes_a_tmrw_login_and_leaves_an_import_alone() {
    let dir = TempDir::new();
    let registry = registry(&dir);
    let created =
        login_account_api_key(
            &registry,
            &dir.join("accounts"),
            "billed",
            || Ok("k".into()),
        )
        .await
        .unwrap();
    let fork = fork_store(&dir.join("fork/auth.json"), "a", "r", FAR);
    import(&registry, Source::Fork, &fork.path, "fork")
        .await
        .unwrap();

    let gone = logout(&registry, "billed").await.unwrap();
    let kept = logout(&registry, "fork").await.unwrap();

    assert!(gone.tokens_removed && !created.path.exists());
    assert!(!kept.tokens_removed && fork.path.exists());
    assert!(registry.load().unwrap().accounts.is_empty());
    assert!(logout(&registry, "fork").await.is_err());
}

#[tokio::test]
async fn the_chosen_account_comes_first_then_the_declared_order() {
    let dir = TempDir::new();
    let registry = registry(&dir);
    let make = |name: &str, access: &str| {
        named(
            name,
            fork_store(&dir.join(&format!("{name}.json")), access, name, FAR),
        )
    };
    registry
        .update(|known| {
            for name in ["ultra", "max", "spare"] {
                known.upsert(make(name, name));
            }
            let billed = Account {
                method: Method::ApiKey,
                ..make("billed", "k")
            };
            known.upsert(billed);
            Ok(())
        })
        .await
        .unwrap();
    let names = |plan: Vec<Account>| plan.into_iter().map(|a| a.name).collect::<Vec<_>>();

    let mut known = registry.load().unwrap();
    // Without a declared order there is nothing to fail over to.
    assert_eq!(names(known.plan(ANTHROPIC, None).unwrap()), ["ultra"]);
    assert_eq!(names(known.plan(ANTHROPIC, Some("max")).unwrap()), ["max"]);

    known
        .set_failover(
            ANTHROPIC,
            &["ultra".into(), "max".into(), "spare".into()],
            false,
        )
        .unwrap();
    assert_eq!(
        names(known.plan(ANTHROPIC, None).unwrap()),
        ["ultra", "max", "spare"]
    );
    assert_eq!(
        names(known.plan(ANTHROPIC, Some("max")).unwrap()),
        ["max", "ultra", "spare"]
    );
    known.set_default(ANTHROPIC, "spare").unwrap();
    assert_eq!(
        names(known.plan(ANTHROPIC, None).unwrap()),
        ["spare", "ultra", "max"]
    );

    // An API key bills per token: it needs the opt-in to enter the order.
    let names_with_key = ["ultra".to_string(), "billed".to_string()];
    assert!(
        known
            .set_failover(ANTHROPIC, &names_with_key, false)
            .is_err()
    );
    known
        .set_failover(ANTHROPIC, &names_with_key, true)
        .unwrap();
    assert_eq!(
        names(known.plan(ANTHROPIC, Some("ultra")).unwrap()),
        ["ultra", "billed"]
    );
    known.api_key_failover.clear();
    assert_eq!(
        names(known.plan(ANTHROPIC, Some("ultra")).unwrap()),
        ["ultra"]
    );

    let error = known.plan(ANTHROPIC, Some("nope")).unwrap_err();
    assert!(
        error.contains("known: ultra, max, spare, billed"),
        "{error}"
    );
    assert!(
        known
            .plan("other", Some("x"))
            .unwrap_err()
            .contains("none is registered")
    );
    assert!(known.plan("other", None).unwrap().is_empty());
}

#[tokio::test]
async fn an_exhausted_window_moves_the_request_to_the_next_account_and_stays_there() {
    let server = TestServer::start(vec![
        quota_429(),
        Reply::sse(TOOLS_SSE).with_headers(&ALLOWED),
        Reply::sse(TOOLS_SSE).with_headers(&ALLOWED),
    ])
    .await;
    let dir = TempDir::new();
    let registry = registry(&dir);
    let (fork_path, claude_dir) = token_dirs(&dir);
    let ultra = named(
        "ultra",
        fork_store(&fork_path, "ultra-access", "ultra-refresh", FAR),
    );
    let max = named(
        "max",
        claude_store(&claude_dir, "max-access", "max-refresh", FAR),
    );
    let provider = provider(&server, &dir, &registry, &[ultra, max]).await;

    let events = collect(&provider).await;
    let again = collect(&provider).await;

    assert!(matches!(
        events.last().unwrap(),
        Ok(StreamEvent::MessageDone { .. })
    ));
    assert!(again.iter().all(Result::is_ok));
    let sent = server.requests();
    let tokens: Vec<_> = sent
        .iter()
        .map(|r| r.headers["authorization"].as_str())
        .collect();
    // The second request does not ask the exhausted account again.
    assert_eq!(
        tokens,
        [
            "Bearer ultra-access",
            "Bearer max-access",
            "Bearer max-access"
        ]
    );
    let switches = common::switches(&events);
    assert_eq!(switches.len(), 1);
    assert_eq!(
        (switches[0].from.as_str(), switches[0].to.as_str()),
        ("ultra", "max")
    );
    assert!(
        switches[0]
            .reason
            .starts_with("five_hour window exhausted, resets in"),
        "{}",
        switches[0].reason
    );
    assert!(common::switches(&again).is_empty());

    // The quota of each account is stored where the router will look for it.
    let known = registry.load().unwrap();
    let ultra = known
        .get(ANTHROPIC, "ultra")
        .unwrap()
        .quota
        .clone()
        .unwrap();
    assert_eq!(ultra.status, "rejected");
    assert_eq!(ultra.claim.as_deref(), Some("five_hour"));
    assert_eq!(ultra.five_hour.unwrap().utilization, 1.0);
    assert_eq!(ultra.seven_day.unwrap().utilization, 0.31);
    let max = known.get(ANTHROPIC, "max").unwrap().quota.clone().unwrap();
    assert_eq!(max.status, "allowed");
    assert_eq!(max.five_hour.as_ref().unwrap().utilization, 0.12);
    assert_eq!(max.five_hour.unwrap().reset, Some(4_102_444_800));
}

#[tokio::test]
async fn a_transient_429_does_not_switch_accounts() {
    let overloaded = || Reply::api_error(429, "rate_limit_error", "Overloaded, slow down");
    let warned = [
        ("anthropic-ratelimit-unified-status", "allowed_warning"),
        ("anthropic-ratelimit-unified-5h-utilization", "0.9"),
    ];
    let server = TestServer::start(vec![
        overloaded(),
        overloaded().with_headers(&warned),
        // Even a body that talks about a limit: the headers say the windows are open.
        Reply::api_error(429, "rate_limit_error", "You hit your limit").with_headers(&warned),
    ])
    .await;
    let dir = TempDir::new();
    let registry = registry(&dir);
    let (fork_path, claude_dir) = token_dirs(&dir);
    let ultra = named("ultra", fork_store(&fork_path, "ultra-access", "r1", FAR));
    let max = named("max", claude_store(&claude_dir, "max-access", "r2", FAR));
    let provider = provider(&server, &dir, &registry, &[ultra, max]).await;

    for _ in 0..3 {
        let mut events = collect(&provider).await;
        assert!(common::switches(&events).is_empty());
        let error = events.remove(0).unwrap_err();
        assert_eq!(error.kind, ErrorKind::RateLimited);
        assert!(
            error.message.starts_with("account 'ultra': HTTP 429"),
            "{}",
            error.message
        );
    }

    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn a_429_body_that_names_the_usage_limit_counts_when_there_are_no_headers() {
    let server = TestServer::start(vec![
        Reply::api_error(429, "rate_limit_error", "Claude usage limit reached"),
        Reply::sse(TOOLS_SSE),
    ])
    .await;
    let dir = TempDir::new();
    let registry = registry(&dir);
    let (fork_path, claude_dir) = token_dirs(&dir);
    let ultra = named("ultra", fork_store(&fork_path, "ultra-access", "r1", FAR));
    let max = named("max", claude_store(&claude_dir, "max-access", "r2", FAR));
    let provider = provider(&server, &dir, &registry, &[ultra, max]).await;

    let events = collect(&provider).await;
    assert!(events.iter().all(Result::is_ok));

    let switches = common::switches(&events);
    assert_eq!(switches[0].reason, "unknown window exhausted");
    assert_eq!(
        server.requests()[1].headers["authorization"],
        "Bearer max-access"
    );
}

#[tokio::test]
async fn a_failover_never_lands_on_an_api_key_unless_the_user_opted_in() {
    let dir = TempDir::new();
    let registry = registry(&dir);
    let (fork_path, _) = token_dirs(&dir);
    let ultra = named("ultra", fork_store(&fork_path, "ultra-access", "r1", FAR));
    let billed = login_account_api_key(&registry, &dir.join("accounts"), "billed", || {
        Ok("sk-ant-api03-KEY".into())
    })
    .await
    .unwrap();
    registry
        .update(|known| {
            known.upsert(ultra.clone());
            // A hand-edited registry that names the key without the opt-in.
            known
                .failover
                .insert(ANTHROPIC.into(), vec!["ultra".into(), "billed".into()]);
            Ok(())
        })
        .await
        .unwrap();

    let chain = registry
        .load()
        .unwrap()
        .plan(ANTHROPIC, Some("ultra"))
        .unwrap();
    assert_eq!(chain.len(), 1);
    let server = TestServer::start(vec![quota_429(), Reply::sse(TOOLS_SSE)]).await;
    let config_dir = TempDir::new();
    let mut config = config(&server, &config_dir);
    config.accounts = AccountPlan::new(chain, registry.clone());
    let error = collect(&AnthropicProvider::with_config(config))
        .await
        .remove(0)
        .unwrap_err();

    assert_eq!(error.kind, ErrorKind::QuotaExhausted);
    assert!(
        error.message.contains("ultra: five_hour window exhausted"),
        "{}",
        error.message
    );
    assert_eq!(server.requests().len(), 1, "no request went to the API key");

    // With the opt-in the key is the last stop, and it is called as an API key.
    registry
        .update(|known| known.set_failover(ANTHROPIC, &["ultra".into(), "billed".into()], true))
        .await
        .unwrap();
    let chain = registry
        .load()
        .unwrap()
        .plan(ANTHROPIC, Some("ultra"))
        .unwrap();
    assert_eq!(chain.len(), 2);
    let server = TestServer::start(vec![quota_429(), Reply::sse(TOOLS_SSE)]).await;
    let mut config = common::config(&server, &config_dir);
    config.accounts = AccountPlan::new(chain, registry.clone());
    assert!(
        collect(&AnthropicProvider::with_config(config))
            .await
            .iter()
            .all(Result::is_ok)
    );
    let sent = server.requests();
    assert_eq!(sent[1].headers["x-api-key"], "sk-ant-api03-KEY");
    assert!(!sent[1].headers.contains_key("authorization"));
    assert_eq!(billed.method, Method::ApiKey);
}

#[tokio::test]
async fn every_account_exhausted_is_one_quota_error_naming_each() {
    let server = TestServer::start(vec![quota_429(), quota_429()]).await;
    let dir = TempDir::new();
    let registry = registry(&dir);
    let (fork_path, claude_dir) = token_dirs(&dir);
    let ultra = named("ultra", fork_store(&fork_path, "ultra-access", "r1", FAR));
    let max = named("max", claude_store(&claude_dir, "max-access", "r2", FAR));
    let provider = provider(&server, &dir, &registry, &[ultra, max]).await;

    let events = collect(&provider).await;
    let error = events.iter().find_map(|event| event.clone().err()).unwrap();

    assert_eq!(error.kind, ErrorKind::QuotaExhausted);
    assert!(error.message.contains("ultra: five_hour") && error.message.contains("max: five_hour"));
    assert_eq!(server.requests().len(), 2);
    assert_eq!(common::switches(&events).len(), 1);
}

#[tokio::test]
async fn without_accounts_a_quota_429_is_still_typed_and_nothing_is_stored() {
    let server = TestServer::start(vec![quota_429()]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    common::write_fork(&config, "fork-access", "r", FAR, 0o600);

    let error = collect(&AnthropicProvider::with_config(config))
        .await
        .remove(0)
        .unwrap_err();

    assert_eq!(error.kind, ErrorKind::QuotaExhausted);
}

/// The holder of delegated accounts, its answer fixed by the test.
#[derive(Debug)]
struct FixedHolder(Option<&'static str>);

impl tmrw_provider::TokenHolder for FixedHolder {
    fn fresh<'a>(
        &'a self,
        _: &'a str,
        _: &'a Account,
    ) -> futures::future::BoxFuture<'a, Result<tmrw_provider::AccessToken, String>> {
        let answer = self
            .0
            .map(|access| tmrw_provider::AccessToken {
                access: tmrw_provider::Secret::new(access),
                expires: FAR,
                account_id: None,
            })
            .ok_or_else(|| "ssh: no route to host".to_owned());
        Box::pin(async move { answer })
    }
}

fn delegated_store(path: &Path, access: &str, expires: u64) -> Account {
    let delegation = tmrw_provider::Delegation::new(
        tmrw_provider::ANTHROPIC,
        tmrw_provider::AccessToken {
            access: tmrw_provider::Secret::new(access),
            expires,
            account_id: None,
        },
        "poste",
    );
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, delegation.to_bytes()).unwrap();
    account(Source::Tmrw, path)
}

#[tokio::test]
async fn a_delegated_token_the_api_refuses_is_renewed_by_the_holder_once() {
    let server = TestServer::start(vec![
        Reply::api_error(401, "authentication_error", "OAuth token has expired"),
        Reply::sse(TOOLS_SSE).with_headers(&ALLOWED),
    ])
    .await;
    let dir = TempDir::new();
    let registry = registry(&dir);
    let work = named(
        "work",
        delegated_store(&dir.join("sent/auth.json"), "stale", FAR),
    );
    let mut provider_config = config(&server, &dir);
    provider_config.accounts = AccountPlan::new(vec![work.clone()], registry.clone());
    provider_config.holder = Some(std::sync::Arc::new(FixedHolder(Some("fresh"))));
    let provider = AnthropicProvider::with_config(provider_config);

    let events = collect(&provider).await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let tokens: Vec<_> = server
        .requests()
        .iter()
        .map(|r| r.headers["authorization"].clone())
        .collect();
    assert_eq!(tokens, ["Bearer stale", "Bearer fresh"]);
    let stored = read(&work.path);
    assert_eq!(stored["anthropic"]["access"], "fresh");
    assert!(stored["anthropic"].get("refresh").is_none());
}

#[tokio::test]
async fn an_expired_delegation_with_its_holder_out_of_reach_moves_to_the_next_account() {
    let server = TestServer::start(vec![Reply::sse(TOOLS_SSE).with_headers(&ALLOWED)]).await;
    let dir = TempDir::new();
    let registry = registry(&dir);
    let (fork_path, _) = token_dirs(&dir);
    let work = named(
        "work",
        delegated_store(&dir.join("sent/auth.json"), "stale", 1),
    );
    let perso = named(
        "perso",
        fork_store(&fork_path, "perso-access", "perso-refresh", FAR),
    );
    let mut provider_config = config(&server, &dir);
    provider_config.accounts = AccountPlan::new(vec![work, perso], registry.clone());
    provider_config.holder = Some(std::sync::Arc::new(FixedHolder(None)));
    let provider = AnthropicProvider::with_config(provider_config);

    let events = collect(&provider).await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let switches = common::switches(&events);
    assert_eq!(
        (switches[0].from.as_str(), switches[0].to.as_str()),
        ("work", "perso")
    );
    assert_eq!(
        switches[0].reason,
        "delegated account: the workstation poste is unreachable"
    );
    assert_eq!(
        server.requests()[0].headers["authorization"],
        "Bearer perso-access"
    );
}

#[tokio::test]
async fn an_expired_delegation_alone_says_its_holder_is_out_of_reach() {
    let server = TestServer::start(Vec::new()).await;
    let dir = TempDir::new();
    let registry = registry(&dir);
    let work = named(
        "work",
        delegated_store(&dir.join("sent/auth.json"), "stale", 1),
    );
    let mut provider_config = config(&server, &dir);
    provider_config.accounts = AccountPlan::new(vec![work], registry.clone());
    provider_config.holder = Some(std::sync::Arc::new(FixedHolder(None)));
    let provider = AnthropicProvider::with_config(provider_config);

    let events = collect(&provider).await;

    let error = events.last().unwrap().as_ref().unwrap_err();
    assert_eq!(
        error.message,
        "account 'work': delegated account: the workstation poste is unreachable"
    );
    assert!(!error.message.contains("stale"));
}

#[tokio::test]
async fn a_delegation_replaces_the_login_sent_before_under_the_same_name() {
    let dir = TempDir::new();
    let registry = registry(&dir);
    let old = claude_store(&dir.join("sent"), "a", "old-refresh", FAR);
    import(&registry, Source::ClaudeCode, &old.path, "work")
        .await
        .unwrap();
    let new = delegated_store(&dir.join("sent/auth.json"), "acc", FAR);
    let imported = import(&registry, Source::Tmrw, &new.path, "work")
        .await
        .unwrap();
    assert!(imported.added);
    let known = registry.load().unwrap();
    let work = known.get(ANTHROPIC, "work").unwrap();
    assert_eq!(work.path, new.path);
    assert_eq!(work.method, Method::Oauth);
    assert!(work.delegation().is_some());
}
