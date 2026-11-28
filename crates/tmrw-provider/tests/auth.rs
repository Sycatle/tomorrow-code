mod common;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{
    FAR, Reply, TempDir, TestServer, collect, config, endpoints, fixture, mode, now_ms, tokens,
    write_claude, write_fork,
};
use fs4::FileExt;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use tmrw_provider::{
    AnthropicProvider, AuthStore, ErrorKind, Secret, StoredCredential, StreamEvent, login_with,
};

const TOOLS_SSE: &str = include_str!("fixtures/message_tools.sse");
const TOKEN_REPLY: &str =
    r#"{"access_token":"new-access","refresh_token":"new-refresh","expires_in":3600}"#;

fn query(url: &str, name: &str) -> String {
    url.split_once('?')
        .unwrap()
        .1
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .unwrap()
        .to_owned()
}

fn read(path: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test]
async fn login_runs_pkce_and_stores_tokens_with_mode_0600() {
    let server = TestServer::start(vec![Reply::json(200, TOKEN_REPLY)]).await;
    let dir = TempDir::new();
    let store = AuthStore::new(dir.join("data/tmrw/auth.json"));
    let mut shown = String::new();

    login_with(
        &reqwest::Client::new(),
        &endpoints(&server),
        &store,
        |url| {
            shown = url.to_owned();
            Ok(format!("pasted-code#{}\n", query(url, "state")))
        },
    )
    .await
    .unwrap();

    assert!(shown.starts_with("https://auth.example.test/authorize?"));
    assert_eq!(query(&shown, "code_challenge_method"), "S256");
    assert_eq!(query(&shown, "response_type"), "code");
    let scopes = query(&shown, "scope");
    assert!(scopes.contains("user%3Ainference"), "{scopes}");
    assert!(!scopes.contains("create_api_key"), "{scopes}");
    let Some(StoredCredential::OAuth(saved)) = store.load().unwrap() else {
        panic!("login stores an OAuth entry");
    };
    assert_eq!(saved.access.expose(), "new-access");
    assert_eq!(saved.refresh.expose(), "new-refresh");
    assert_eq!(mode(store.path()), 0o600);

    // The verifier sent to the token endpoint matches the challenge shown to the user.
    let sent = server.requests().remove(0);
    let body: Value = serde_json::from_str(&sent.body).unwrap();
    assert_eq!(body["grant_type"], "authorization_code");
    assert_eq!(body["code"], "pasted-code");
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(body["code_verifier"].as_str().unwrap())),
        query(&shown, "code_challenge")
    );
}

#[tokio::test]
async fn login_rejects_a_code_from_another_attempt() {
    let server = TestServer::start(vec![Reply::json(200, TOKEN_REPLY)]).await;
    let dir = TempDir::new();
    let store = AuthStore::new(dir.join("auth.json"));

    let error = login_with(&reqwest::Client::new(), &endpoints(&server), &store, |_| {
        Ok("code#wrong-state".into())
    })
    .await
    .unwrap_err();

    assert_eq!(error.kind, ErrorKind::Auth);
    assert!(server.requests().is_empty());
    assert!(!dir.join("auth.json").exists());
}

#[tokio::test]
async fn expired_tmrw_login_is_refreshed_and_rewritten_in_tmrw_store() {
    let server =
        TestServer::start(vec![Reply::json(200, TOKEN_REPLY), Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    config
        .tmrw_auth
        .save_oauth(&tokens("old-access", "old-refresh", 0))
        .unwrap();
    let provider = AnthropicProvider::with_config(config.clone());

    let events = collect(&provider).await;

    assert!(matches!(
        events.last().unwrap(),
        Ok(StreamEvent::MessageDone { .. })
    ));
    let sent = server.requests();
    assert_eq!(sent[0].path, "/oauth/token");
    let body: Value = serde_json::from_str(&sent[0].body).unwrap();
    assert_eq!(body["grant_type"], "refresh_token");
    assert_eq!(body["refresh_token"], "old-refresh");
    assert_eq!(sent[1].headers["authorization"], "Bearer new-access");
    let Some(StoredCredential::OAuth(saved)) = config.tmrw_auth.load().unwrap() else {
        panic!("still an OAuth entry");
    };
    assert_eq!(saved.refresh.expose(), "new-refresh");
    assert_eq!(mode(config.tmrw_auth.path()), 0o600);
}

#[tokio::test]
async fn refreshed_fork_login_goes_back_to_the_fork_file_untouched_otherwise() {
    let server =
        TestServer::start(vec![Reply::json(200, TOKEN_REPLY), Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_fork(&config, "old-access", "old-refresh", 0, 0o640);
    write_claude(&config, "claude-access", "claude-refresh", FAR, 0o600);
    let claude_before = std::fs::read(&config.claude_credentials_path).unwrap();
    let provider = AnthropicProvider::with_config(config.clone());

    collect(&provider).await;

    let sent = server.requests();
    assert_eq!(sent[1].headers["authorization"], "Bearer new-access");
    let fork = read(&config.fork_auth_path);
    assert_eq!(fork["anthropic"]["access"], "new-access");
    assert_eq!(fork["anthropic"]["refresh"], "new-refresh");
    assert!(fork["anthropic"]["expires"].as_u64().unwrap() > now_ms());
    // Other fields and entries survive, and so does the mode.
    assert_eq!(fork["anthropic"]["type"], "oauth");
    assert_eq!(fork["anthropic"]["accountId"], "acct-fork");
    assert_eq!(fork["openai"], fixture("fork_auth.json")["openai"]);
    assert_eq!(mode(&config.fork_auth_path), 0o640);
    // Nothing else was written, and no temp file is left behind.
    assert_eq!(
        std::fs::read(&config.claude_credentials_path).unwrap(),
        claude_before
    );
    assert!(!config.tmrw_auth.path().exists());
    let leftovers: Vec<_> = std::fs::read_dir(config.fork_auth_path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test]
async fn refreshed_claude_code_login_goes_back_to_claude_code_file() {
    let server =
        TestServer::start(vec![Reply::json(200, TOKEN_REPLY), Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_claude(&config, "old-access", "old-refresh", 0, 0o600);
    let provider = AnthropicProvider::with_config(config.clone());

    collect(&provider).await;

    let sent = server.requests();
    assert_eq!(sent[1].headers["authorization"], "Bearer new-access");
    let claude = read(&config.claude_credentials_path);
    let before = fixture("claude_credentials.json");
    assert_eq!(claude["claudeAiOauth"]["accessToken"], "new-access");
    assert_eq!(claude["claudeAiOauth"]["refreshToken"], "new-refresh");
    assert!(claude["claudeAiOauth"]["expiresAt"].as_u64().unwrap() > now_ms());
    for field in [
        "refreshTokenExpiresAt",
        "scopes",
        "subscriptionType",
        "rateLimitTier",
    ] {
        assert_eq!(
            claude["claudeAiOauth"][field], before["claudeAiOauth"][field],
            "{field}"
        );
    }
    assert_eq!(claude["mcpOAuth"], before["mcpOAuth"]);
    assert_eq!(mode(&config.claude_credentials_path), 0o600);
    assert!(!config.tmrw_auth.path().exists());
}

#[tokio::test]
async fn refresh_happens_only_inside_the_sixty_second_margin() {
    // Valid for two more minutes: no refresh.
    let server = TestServer::start(vec![Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_fork(
        &config,
        "fork-access",
        "fork-refresh",
        now_ms() + 120_000,
        0o600,
    );
    collect(&AnthropicProvider::with_config(config)).await;
    let sent = server.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].path, "/v1/messages");
    assert_eq!(sent[0].headers["authorization"], "Bearer fork-access");

    // Expiring in thirty seconds: refresh.
    let server =
        TestServer::start(vec![Reply::json(200, TOKEN_REPLY), Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let config = common::config(&server, &dir);
    write_fork(
        &config,
        "fork-access",
        "fork-refresh",
        now_ms() + 30_000,
        0o600,
    );
    collect(&AnthropicProvider::with_config(config)).await;
    assert_eq!(server.requests()[0].path, "/oauth/token");
}

#[tokio::test]
async fn token_refreshed_by_another_process_while_waiting_for_the_lock_is_reused() {
    let server = TestServer::start(vec![Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_fork(&config, "stale-access", "stale-refresh", 0, 0o600);
    // Another process holds the refresh lock.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(config.fork_auth_path.with_file_name("auth.json.lock"))
        .unwrap();
    FileExt::lock(&lock).unwrap();
    let provider = AnthropicProvider::with_config(config.clone());
    let request = tokio::spawn(async move { collect(&provider).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // It refreshed while we waited.
    write_fork(&config, "other-access", "other-refresh", FAR, 0o600);
    FileExt::unlock(&lock).unwrap();
    let events = request.await.unwrap();

    assert!(events.iter().all(Result::is_ok));
    let sent = server.requests();
    assert_eq!(sent.len(), 1, "the token endpoint is not called");
    assert_eq!(sent[0].headers["authorization"], "Bearer other-access");
}

#[tokio::test]
async fn failed_refresh_reports_the_code_without_leaking_secrets() {
    let server = TestServer::start(vec![Reply::json(
        400,
        r#"{"error":"invalid_grant","error_description":"refresh token old-refresh is dead"}"#,
    )])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_fork(&config, "old-access", "old-refresh", 0, 0o600);
    let provider = AnthropicProvider::with_config(config.clone());

    let events = collect(&provider).await;

    let error = events[0].as_ref().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Auth);
    assert!(error.message.contains("invalid_grant"));
    assert!(!error.message.contains("old-refresh"));
    // The file is untouched.
    assert_eq!(
        read(&config.fork_auth_path)["anthropic"]["refresh"],
        "old-refresh"
    );
}

#[test]
fn save_keeps_other_entries_and_tightens_permissions() {
    let dir = TempDir::new();
    let path = dir.join("auth.json");
    std::fs::write(&path, r#"{"openai":{"type":"api","key":"other"}}"#).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let store = AuthStore::new(&path);

    store.save_oauth(&tokens("a", "r", 42)).unwrap();

    let file = read(&path);
    assert_eq!(file["openai"]["key"], "other");
    assert_eq!(file["anthropic"]["type"], "oauth");
    assert_eq!(mode(&path), 0o600);
    assert_eq!(
        store.load().unwrap(),
        Some(StoredCredential::OAuth(tokens("a", "r", 42)))
    );
}

#[test]
fn tmrw_store_holds_one_anthropic_entry_oauth_or_api_key() {
    let dir = TempDir::new();
    let store = AuthStore::new(dir.join("tmrw/auth.json"));
    assert_eq!(store.load().unwrap(), None);

    store
        .save_api_key(&Secret::new("sk-ant-api03-KEY"))
        .unwrap();
    assert_eq!(mode(store.path()), 0o600);
    assert_eq!(
        store.load().unwrap(),
        Some(StoredCredential::ApiKey(Secret::new("sk-ant-api03-KEY")))
    );
    assert!(store.save_api_key(&Secret::new("")).is_err());

    store.save_oauth(&tokens("a", "r", 1)).unwrap();
    let file = read(store.path());
    assert_eq!(file["anthropic"]["type"], "oauth");
    assert!(file["anthropic"].get("key").is_none());
}

#[tokio::test]
async fn secrets_never_appear_in_debug_or_display() {
    let server = TestServer::start(vec![]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    let provider = AnthropicProvider::with_config(config.clone());
    let oauth = tokens("secret-access", "secret-refresh", 1);

    let shown = [
        format!("{:?}", Secret::new("secret-value")),
        format!("{}", Secret::new("secret-value")),
        format!("{oauth:?}"),
        format!("{:?}", StoredCredential::OAuth(oauth.clone())),
        format!("{:?}", StoredCredential::ApiKey(Secret::new("secret-key"))),
        format!("{config:?}"),
        format!("{provider:?}"),
    ]
    .join("\n");

    assert!(!shown.contains("secret"), "{shown}");
    assert!(shown.contains("redacted"));
}
