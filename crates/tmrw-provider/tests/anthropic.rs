mod common;

use common::{FAR, Reply, TempDir, TestServer, collect, config, request, write_claude, write_fork};
use futures::StreamExt;
use serde_json::{Value, json};
use tmrw_provider::{
    AnthropicProvider, ApiKeyHelper, Compaction, ContentBlock, DEFAULT_HELPER_TTL, ErrorKind,
    Feature, Message, Provider, Recorded, Request, ResultBlock, Role, Secret, ServerClearing,
    SharedMessage, StopReason, StreamEvent, ThinkingKeep, ToolContent, ToolSpec, ToolUseClearing,
    Usage,
};

const TOOLS_SSE: &str = include_str!("fixtures/message_tools.sse");
const ERROR_SSE: &str = include_str!("fixtures/error_event.sse");
const TRUNCATED_SSE: &str = include_str!("fixtures/truncated.sse");
const CLIENT_BLOCKED: &str = "This credential is only authorized for use with Claude Code and cannot be used for other API requests.";

/// A server and a provider whose only credential is a valid login in the fork's `auth.json`.
async fn with_fork_login(replies: Vec<Reply>) -> (TestServer, TempDir, AnthropicProvider) {
    let server = TestServer::start(replies).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_fork(&config, "fork-access", "fork-refresh", FAR, 0o600);
    (server, dir, AnthropicProvider::with_config(config))
}

#[tokio::test]
async fn replays_text_thinking_tool_use_and_usage() {
    let (_server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;

    let events: Vec<_> = collect(&provider)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();

    // The answer begins with what the request read from the cache and wrote to it.
    assert!(
        matches!(
            &events[0],
            StreamEvent::Started { usage }
                if usage.input_tokens == 25 && usage.cache_read_input_tokens == 4_000
        ),
        "{:?}",
        events[0]
    );
    let thinking = ContentBlock::Thinking {
        thinking: "The user wants the weather.".into(),
        signature: "EqQBCgIYAhIM".into(),
    };
    let text = ContentBlock::Text {
        text: "Let me check the weather.".into(),
    };
    let tool_use = ContentBlock::ToolUse {
        id: "toolu_01Fixture".into(),
        name: "get_weather".into(),
        input: json!({"city": "Paris", "days": 3}),
    };
    // Each block is given as it completes, then the message holds them all.
    assert_eq!(
        events[1..],
        vec![
            StreamEvent::ThinkingDelta {
                text: "The user wants ".into()
            },
            StreamEvent::ThinkingDelta {
                text: "the weather.".into()
            },
            StreamEvent::BlockDone {
                block: thinking.clone()
            },
            StreamEvent::TextDelta {
                text: "Let me check ".into()
            },
            StreamEvent::TextDelta {
                text: "the weather.".into()
            },
            StreamEvent::BlockDone {
                block: text.clone()
            },
            StreamEvent::BlockDone {
                block: tool_use.clone()
            },
            StreamEvent::MessageDone {
                message: Message {
                    role: Role::Assistant,
                    content: vec![thinking, text, tool_use],
                },
                usage: Usage {
                    input_tokens: 25,
                    output_tokens: 87,
                    cache_read_input_tokens: 4000,
                    cache_creation_input_tokens: 120,
                    cache_creation_1h_input_tokens: 100,
                    web_search_requests: 0,
                    ..Usage::default()
                },
                stop_reason: StopReason::ToolUse,
            },
        ]
    );
}

#[tokio::test]
async fn oauth_request_carries_the_claude_code_identity() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;
    collect(&provider).await;

    let sent = server.requests().remove(0);
    let body: Value = serde_json::from_str(&sent.body).unwrap();
    assert_eq!(sent.path, "/v1/messages");
    assert_eq!(sent.headers["authorization"], "Bearer fork-access");
    let betas = &sent.headers["anthropic-beta"];
    assert!(betas.contains("oauth-2025-04-20") && betas.contains("claude-code-20250219"));
    assert!(sent.headers["user-agent"].starts_with("claude-cli/"));
    assert!(!sent.headers.contains_key("x-api-key"));
    assert_eq!(body["stream"], true);
    assert!(
        body["system"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("x-anthropic-billing-header:")
    );
    assert_eq!(
        body["system"][1]["text"],
        "You are Claude Code, Anthropic's official CLI for Claude."
    );
    assert_eq!(body["system"].as_array().unwrap().len(), 2);
    // The caller's system prompt moves to the first user message.
    assert_eq!(body["messages"][0]["content"][0]["text"], "Be brief.\n\n");
    assert_eq!(
        body["messages"][0]["content"][1]["text"],
        "Weather in Paris?"
    );
}

#[tokio::test]
async fn sources_are_tried_in_order_tmrw_fork_claude_code() {
    let server = TestServer::start(vec![
        Reply::sse(TOOLS_SSE),
        Reply::sse(TOOLS_SSE),
        Reply::sse(TOOLS_SSE),
    ])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_claude(&config, "claude-access", "claude-refresh", FAR, 0o600);
    write_fork(&config, "fork-access", "fork-refresh", FAR, 0o600);
    config
        .tmrw_auth
        .save_oauth(&common::tokens("tmrw-access", "tmrw-refresh", FAR))
        .unwrap();
    let provider = AnthropicProvider::with_config(config.clone());

    collect(&provider).await;
    std::fs::remove_file(config.tmrw_auth.path()).unwrap();
    collect(&provider).await;
    std::fs::remove_file(&config.fork_auth_path).unwrap();
    collect(&provider).await;

    let bearers: Vec<_> = server
        .requests()
        .iter()
        .map(|sent| sent.headers["authorization"].clone())
        .collect();
    assert_eq!(
        bearers,
        [
            "Bearer tmrw-access",
            "Bearer fork-access",
            "Bearer claude-access"
        ]
    );
}

#[tokio::test]
async fn fork_api_key_entry_is_not_a_source() {
    let server = TestServer::start(vec![]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    common::write_json(
        &config.fork_auth_path,
        &common::fixture("fork_auth_api_only.json"),
        0o600,
    );
    let provider = AnthropicProvider::with_config(config);

    let events = collect(&provider).await;

    assert_eq!(events[0].as_ref().unwrap_err().kind, ErrorKind::Auth);
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn without_any_source_the_error_invites_to_login() {
    let server = TestServer::start(vec![]).await;
    let dir = TempDir::new();
    let provider = AnthropicProvider::with_config(config(&server, &dir));

    let events = collect(&provider).await;

    assert_eq!(events.len(), 1);
    let error = events[0].as_ref().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Auth);
    assert!(error.message.contains("tmrw login"), "{}", error.message);
    assert!(server.requests().is_empty());
}

/// `ANTHROPIC_API_KEY` must not become a credential. Setting an environment variable is unsafe,
/// so the check runs in a child process that inherits one.
#[tokio::test]
async fn anthropic_api_key_env_is_ignored() {
    if std::env::var_os("TMRW_TEST_CHILD").is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["anthropic_api_key_env_is_ignored", "--exact", "--nocapture"])
            .env("TMRW_TEST_CHILD", "1")
            .env("ANTHROPIC_API_KEY", "sk-ant-env-must-be-ignored")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    assert!(std::env::var_os("ANTHROPIC_API_KEY").is_some());
    let server = TestServer::start(vec![Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let provider = AnthropicProvider::with_config(config(&server, &dir));

    let events = collect(&provider).await;

    assert_eq!(events[0].as_ref().unwrap_err().kind, ErrorKind::Auth);
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn opted_in_api_key_is_used_and_a_login_replaces_it() {
    let server = TestServer::start(vec![Reply::sse(TOOLS_SSE), Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    // A subscription login elsewhere does not matter: the user chose the key.
    write_fork(&config, "fork-access", "fork-refresh", FAR, 0o600);
    config
        .tmrw_auth
        .save_api_key(&Secret::new("sk-ant-api03-OPT-IN"))
        .unwrap();
    let provider = AnthropicProvider::with_config(config.clone());

    collect(&provider).await;
    config
        .tmrw_auth
        .save_oauth(&common::tokens("tmrw-access", "tmrw-refresh", FAR))
        .unwrap();
    collect(&provider).await;

    let sent = server.requests();
    assert_eq!(sent[0].headers["x-api-key"], "sk-ant-api03-OPT-IN");
    assert!(!sent[0].headers.contains_key("authorization"));
    let body: Value = serde_json::from_str(&sent[0].body).unwrap();
    assert_eq!(body["system"][0]["text"], "Be brief.");
    assert_eq!(sent[1].headers["authorization"], "Bearer tmrw-access");
    assert!(!sent[1].headers.contains_key("x-api-key"));
}

#[tokio::test]
async fn the_api_key_helper_serves_without_a_login_and_a_refused_key_is_asked_again() {
    let server = TestServer::start(vec![
        Reply::api_error(401, "authentication_error", "invalid x-api-key"),
        Reply::sse(TOOLS_SSE),
    ])
    .await;
    let dir = TempDir::new();
    let mut config = config(&server, &dir);
    let runs = dir.join("runs");
    config.api_key_helper = Some(ApiKeyHelper::new(
        format!("echo run >> '{}'; echo sk-ant-helper", runs.display()),
        DEFAULT_HELPER_TTL,
    ));
    let provider = AnthropicProvider::with_config(config);

    let refused = collect(&provider).await;
    collect(&provider).await;

    assert_eq!(refused[0].as_ref().unwrap_err().kind, ErrorKind::Auth);
    let sent = server.requests();
    for request in &sent {
        assert_eq!(request.headers["x-api-key"], "sk-ant-helper");
        assert!(!request.headers.contains_key("authorization"));
    }
    assert_eq!(std::fs::read_to_string(runs).unwrap().lines().count(), 2);
}

#[tokio::test]
async fn a_subscription_login_comes_before_the_api_key_helper() {
    let server = TestServer::start(vec![Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let mut config = config(&server, &dir);
    write_fork(&config, "fork-access", "fork-refresh", FAR, 0o600);
    let runs = dir.join("runs");
    config.api_key_helper = Some(ApiKeyHelper::new(
        format!("echo run >> '{}'; echo sk-ant-helper", runs.display()),
        DEFAULT_HELPER_TTL,
    ));
    let provider = AnthropicProvider::with_config(config);

    collect(&provider).await;

    let sent = server.requests();
    assert_eq!(sent[0].headers["authorization"], "Bearer fork-access");
    assert!(!sent[0].headers.contains_key("x-api-key"));
    assert!(!runs.exists(), "the helper never ran");
}

#[tokio::test]
async fn unauthorized_client_stops_with_an_explicit_error_and_no_replay() {
    let (server, _dir, provider) = with_fork_login(vec![
        Reply::api_error(403, "permission_error", CLIENT_BLOCKED),
        Reply::sse(TOOLS_SSE),
    ])
    .await;

    let events = collect(&provider).await;

    assert_eq!(events.len(), 1);
    let error = events[0].as_ref().unwrap_err();
    assert_eq!(error.kind, ErrorKind::UnauthorizedClient);
    assert!(error.message.contains("refused the Claude subscription"));
    assert!(error.message.contains("tmrw login --api-key"));
    assert!(error.message.contains(CLIENT_BLOCKED));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn http_errors_map_to_error_kinds() {
    let cases = [
        (
            401,
            "authentication_error",
            "invalid bearer token",
            ErrorKind::Auth,
        ),
        (403, "permission_error", "Forbidden", ErrorKind::Auth),
        (
            403,
            "permission_error",
            CLIENT_BLOCKED,
            ErrorKind::UnauthorizedClient,
        ),
        (
            401,
            "authentication_error",
            "unauthorized_client",
            ErrorKind::UnauthorizedClient,
        ),
        (
            403,
            "permission_error",
            "OAuth authentication is currently not supported.",
            ErrorKind::UnauthorizedClient,
        ),
        (429, "rate_limit_error", "slow down", ErrorKind::RateLimited),
        (529, "overloaded_error", "Overloaded", ErrorKind::Overloaded),
        (
            400,
            "invalid_request_error",
            "bad field",
            ErrorKind::InvalidRequest,
        ),
        (
            404,
            "not_found_error",
            "model: nope",
            ErrorKind::InvalidRequest,
        ),
        (500, "api_error", "Internal server error", ErrorKind::Server),
        (503, "api_error", "unavailable", ErrorKind::Server),
    ];
    for (status, kind, message, expected) in cases {
        let (server, _dir, provider) =
            with_fork_login(vec![Reply::api_error(status, kind, message)]).await;

        let events = collect(&provider).await;

        let error = events[0].as_ref().unwrap_err();
        assert_eq!(error.kind, expected, "{status} {kind} {message}");
        assert!(error.message.contains(message), "{}", error.message);
        assert_eq!(events.len(), 1);
        assert_eq!(server.requests().len(), 1, "no replay");
    }
}

#[tokio::test]
async fn non_json_error_body_is_still_classified() {
    let (_server, _dir, provider) =
        with_fork_login(vec![Reply::json(502, "<html>Bad gateway</html>")]).await;

    let events = collect(&provider).await;

    let error = events[0].as_ref().unwrap_err();
    assert_eq!(error.kind, ErrorKind::Server);
    assert!(error.message.contains("Bad gateway"));
}

#[tokio::test]
async fn error_event_in_stream_maps_to_overloaded() {
    let (_server, _dir, provider) = with_fork_login(vec![Reply::sse(ERROR_SSE)]).await;

    let events = collect(&provider).await;

    assert_eq!(events.len(), 3);
    assert!(matches!(
        events[0].as_ref().unwrap(),
        StreamEvent::Started { .. }
    ));
    assert_eq!(
        events[1].as_ref().unwrap(),
        &StreamEvent::TextDelta {
            text: "Partial".into()
        }
    );
    assert_eq!(events[2].as_ref().unwrap_err().kind, ErrorKind::Overloaded);
}

#[tokio::test]
async fn truncated_stream_is_a_network_error() {
    let (_server, _dir, provider) = with_fork_login(vec![Reply::sse(TRUNCATED_SSE)]).await;

    let events = collect(&provider).await;

    assert_eq!(
        events.last().unwrap().as_ref().unwrap_err().kind,
        ErrorKind::Network
    );
}

#[tokio::test]
async fn unreachable_server_is_a_network_error() {
    let server = TestServer::start(vec![]).await;
    let dir = TempDir::new();
    let mut cfg = config(&server, &dir);
    write_fork(&cfg, "fork-access", "fork-refresh", FAR, 0o600);
    // Nothing listens on port 1.
    cfg.base_url = "http://127.0.0.1:1".into();
    let provider = AnthropicProvider::with_config(cfg);

    let events = collect(&provider).await;

    assert_eq!(events[0].as_ref().unwrap_err().kind, ErrorKind::Network);
}

#[tokio::test]
async fn tools_are_sent_in_the_anthropic_shape() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;
    let mut req = request();
    req.tools = vec![tmrw_provider::ToolSpec {
        defer_loading: false,
        name: "get_weather".into(),
        description: "Weather".into(),
        input_schema: json!({"type": "object"}),
    }]
    .into();
    let _: Vec<_> = provider.stream(req).collect().await;

    let body: Value = serde_json::from_str(&server.requests()[0].body).unwrap();
    assert_eq!(body["tools"][0]["name"], "get_weather");
    assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
}

fn tool(name: &str, schema: Value) -> ToolSpec {
    ToolSpec {
        defer_loading: false,
        name: name.into(),
        description: format!("{name} tool"),
        input_schema: schema,
    }
}

/// A message as a journal row holds it.
fn legacy(role: Role, json: &str) -> SharedMessage {
    Recorded::parse(role, json.into()).unwrap().into_shared()
}

/// A conversation as the core resends it: the same history, one assistant and one user message
/// longer at each turn.
fn conversation(turns: usize) -> Request {
    let mut req = request();
    req.tools = vec![
        tool(
            "Read",
            json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        ),
        tool(
            "Grep",
            json!({"type": "object", "properties": {"pattern": {"type": "string"}}}),
        ),
    ]
    .into();
    for turn in 0..turns {
        req.messages.push(
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking {
                        thinking: format!("thought {turn}"),
                        signature: "sig".into(),
                    },
                    ContentBlock::ToolUse {
                        id: format!("toolu_{turn}"),
                        name: "Read".into(),
                        input: json!({"path": "a.rs", "limit": turn}),
                    },
                ],
            }
            .into(),
        );
        req.messages.push(
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: format!("toolu_{turn}"),
                    content: "fn main() {}".into(),
                    is_error: false,
                }],
            }
            .into(),
        );
    }
    req
}

async fn sent_bodies(
    provider: &AnthropicProvider,
    server: &TestServer,
    requests: Vec<Request>,
) -> Vec<String> {
    for req in requests {
        let _: Vec<_> = provider.stream(req).collect().await;
    }
    server
        .requests()
        .into_iter()
        .map(|sent| sent.body)
        .collect()
}

/// Every `cache_control` in the body with its path, in document order.
fn breakpoints(value: &Value, path: String, found: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(map) => {
            if let Some(control) = map.get("cache_control") {
                found.push((path.clone(), control.clone()));
            }
            for (key, child) in map {
                breakpoints(child, format!("{path}/{key}"), found);
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                breakpoints(child, format!("{path}/{index}"), found);
            }
        }
        _ => {}
    }
}

fn breakpoints_of(body: &str) -> Vec<(String, Value)> {
    let mut found = Vec::new();
    breakpoints(
        &serde_json::from_str(body).unwrap(),
        String::new(),
        &mut found,
    );
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

#[tokio::test]
async fn prefix_is_identical_byte_for_byte_between_two_turns() {
    let (server, _dir, provider) =
        with_fork_login(vec![Reply::sse(TOOLS_SSE), Reply::sse(TOOLS_SSE)]).await;

    let bodies = sent_bodies(&provider, &server, vec![conversation(3), conversation(4)]).await;

    // Keys are sorted, so `system` and `tools` close the body: that tail is the cached prefix.
    let prefix = |body: &String| body[body.find(r#""system":"#).unwrap()..].to_owned();
    assert_eq!(prefix(&bodies[0]), prefix(&bodies[1]));
    // The moved system prompt and the first user message are part of it too.
    let head = |body: &String| {
        let body: Value = serde_json::from_str(body).unwrap();
        serde_json::to_string(&body["messages"][0]).unwrap()
    };
    assert_eq!(head(&bodies[0]), head(&bodies[1]));
    assert_ne!(bodies[0], bodies[1]);
}

#[tokio::test]
async fn a_model_that_preserves_its_reasoning_drops_a_block_instead_of_failing_on_a_mismatch() {
    let models = [
        "claude-fable-5-2",
        "claude-fable-5-1",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-opus-5",
        "claude-sonnet-4-5",
    ];
    let replies = models.iter().map(|_| Reply::sse(TOOLS_SSE)).collect();
    let (server, _dir, provider) = with_fork_login(replies).await;
    let requests: Vec<Request> = models
        .iter()
        .map(|model| Request {
            model: (*model).into(),
            ..conversation(1)
        })
        .collect();

    for req in requests {
        let _: Vec<_> = provider.stream(req).collect().await;
    }
    let sent = server.requests();

    let wanted = json!({
        "type": "adaptive",
        "block_binding": { "prefix_mismatch_behavior": "drop_block" },
    });
    for (model, sent) in models.iter().zip(&sent).take(5) {
        let body: Value = serde_json::from_str(&sent.body).unwrap();
        // Under `thinking`, not at the top level, with the beta that adds it.
        assert_eq!(body["thinking"], wanted, "{model}");
        assert!(body.get("prefix_mismatch_behavior").is_none(), "{model}");
        let betas = &sent.headers["anthropic-beta"];
        assert!(
            betas.contains("thinking-binding-controls-2026-08-01")
                && betas.contains("oauth-2025-04-20")
                && betas.contains("claude-code-20250219"),
            "{model}: {betas}"
        );
    }
    for (model, sent) in models.iter().zip(&sent).skip(5) {
        let body: Value = serde_json::from_str(&sent.body).unwrap();
        assert!(body.get("thinking").is_none(), "{model}");
        assert!(body.get("prefix_mismatch_behavior").is_none(), "{model}");
        assert!(
            !sent.headers["anthropic-beta"].contains("thinking-binding-controls"),
            "{model}"
        );
    }
}

#[tokio::test]
async fn the_window_follows_the_model_with_no_header() {
    let provider = AnthropicProvider::new();
    for model in ["claude-fable-5-1", "claude-opus-4-6", "claude-haiku-5-5"] {
        assert_eq!(
            provider.capabilities(model).max_context,
            1_000_000,
            "{model}"
        );
    }
    for model in ["claude-sonnet-4-5", "claude-opus-4-5", "unknown"] {
        assert_eq!(provider.capabilities(model).max_context, 200_000, "{model}");
    }
}

#[tokio::test]
async fn the_messages_before_the_tail_go_out_with_the_same_bytes_at_the_next_turn() {
    let (server, _dir, provider) =
        with_fork_login(vec![Reply::sse(TOOLS_SSE), Reply::sse(TOOLS_SSE)]).await;

    let bodies = sent_bodies(&provider, &server, vec![conversation(3), conversation(4)]).await;

    // The tail of the first request starts at the message that ends the previous turn, which
    // carries a 5 min breakpoint; the second one resends the messages before it as they were,
    // then goes on.
    let (short, long) = (&bodies[0], &bodies[1]);
    let history = short.find(r#""messages":["#).unwrap();
    let tail = short.find(r#",{"content":[{"cache_control""#).unwrap();
    assert_eq!(long.find(r#""messages":["#), Some(history));
    assert!(tail > history);
    assert!(long[history..].starts_with(&short[history..tail]));
    assert!(short[history..tail].contains(r#""type":"tool_use""#));
}

#[tokio::test]
async fn a_message_that_is_not_rebuilt_goes_out_exactly_as_it_was_given() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;
    let odd = r#"[ {"type" : "text",  "text":"odd" } ]"#;
    let mut req = request();
    req.messages.push(legacy(Role::Assistant, odd));
    // Three messages follow it: it is before the tail.
    for (role, text) in [
        (Role::User, "and then?"),
        (Role::Assistant, "ok"),
        (Role::User, "go"),
    ] {
        req.messages.push(
            Message {
                role,
                content: vec![ContentBlock::Text { text: text.into() }],
            }
            .into(),
        );
    }

    let bodies = sent_bodies(&provider, &server, vec![req]).await;

    assert!(
        bodies[0].contains(&format!(r#"{{"content":{odd},"role":"assistant"}}"#)),
        "{}",
        bodies[0]
    );
}

/// A message read from a journal row that is not canonical: sent as it is, the breakpoint written
/// in its block when it is in the tail, the last messages that carry the breakpoints. Once it
/// leaves the tail it is sent as it was stored, with no breakpoint.
#[tokio::test]
async fn a_legacy_tail_message_keeps_its_text_around_the_breakpoint_then_goes_as_stored() {
    let (server, _dir, provider) =
        with_fork_login(vec![Reply::sse(TOOLS_SSE), Reply::sse(TOOLS_SSE)]).await;
    let odd = r#"[ {"type" : "text",  "text":"odd" } ]"#;
    let mut first = request();
    first.messages.push(legacy(Role::User, odd));
    let mut second = first.clone();
    for (role, text) in [
        (Role::Assistant, "ok"),
        (Role::User, "go"),
        (Role::Assistant, "done"),
    ] {
        second.messages.push(
            Message {
                role,
                content: vec![ContentBlock::Text { text: text.into() }],
            }
            .into(),
        );
    }
    let stored = format!(r#"{{"content":{odd},"role":"user"}}"#);

    let bodies = sent_bodies(&provider, &server, vec![first, second]).await;

    let marked = r#"{"content":[ {"cache_control":{"ttl":"5m","type":"ephemeral"},"type" : "text",  "text":"odd" } ],"role":"user"}"#;
    assert!(!bodies[0].contains(&stored), "{}", bodies[0]);
    assert!(bodies[0].contains(marked), "{}", bodies[0]);
    assert!(bodies[1].contains(&stored), "{}", bodies[1]);
}

#[tokio::test]
async fn serialization_does_not_depend_on_key_insertion_order() {
    let (server, _dir, provider) =
        with_fork_login(vec![Reply::sse(TOOLS_SSE), Reply::sse(TOOLS_SSE)]).await;
    let schema = |raw: &str| serde_json::from_str::<Value>(raw).unwrap();
    let mut first = request();
    first.tools = vec![tool(
        "Read",
        schema(
            r#"{"type":"object","required":["path"],"properties":{"path":{"type":"string","description":"p"}}}"#,
        ),
    )]
    .into();
    let mut second = request();
    second.tools = vec![tool(
        "Read",
        schema(
            r#"{"properties":{"path":{"description":"p","type":"string"}},"required":["path"],"type":"object"}"#,
        ),
    )]
    .into();

    let bodies = sent_bodies(&provider, &server, vec![first, second]).await;

    assert_eq!(bodies[0], bodies[1]);
}

#[tokio::test]
async fn oauth_breakpoints_cover_tools_moved_system_and_last_block() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;

    let bodies = sent_bodies(&provider, &server, vec![conversation(2)]).await;

    let one_hour = json!({"type": "ephemeral", "ttl": "1h"});
    let five_min = json!({"type": "ephemeral", "ttl": "5m"});
    assert_eq!(
        breakpoints_of(&bodies[0]),
        vec![
            // The moved system prompt, so the point covers tools, `system` and that block.
            ("/messages/0/content/0".to_owned(), one_hour),
            // The end of the previous turn, then the end of this one.
            ("/messages/2/content/0".to_owned(), five_min.clone()),
            ("/messages/4/content/0".to_owned(), five_min),
        ]
    );
    let body: Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(body["messages"][0]["content"][0]["text"], "Be brief.\n\n");
    assert_eq!(body["messages"][4]["content"][0]["type"], "tool_result");
}

#[tokio::test]
async fn deferred_tools_follow_the_last_breakpoint_and_carry_none() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;
    let mut req = conversation(1);
    let mut tools = req.tools.to_vec();
    tools.extend(["mcp__a__one", "mcp__a__two"].map(|name| ToolSpec {
        defer_loading: true,
        ..tool(name, json!({"type": "object"}))
    }));
    req.tools = tools.into();
    let mut messages: Vec<SharedMessage> = req.messages.iter().cloned().collect();
    messages[2] = Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "toolu_0".into(),
            content: ToolContent::Blocks(vec![ResultBlock::ToolReference {
                tool_name: "mcp__a__one".into(),
            }]),
            is_error: false,
        }],
    }
    .into();
    req.messages = messages.into();

    let bodies = sent_bodies(&provider, &server, vec![req]).await;

    let body: Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(body["tools"][2]["defer_loading"], true);
    assert_eq!(body["tools"][3]["defer_loading"], true);
    assert_eq!(body["tools"][1].get("defer_loading"), None);
    assert!(
        breakpoints_of(&bodies[0])
            .iter()
            .all(|(path, _)| path != "/tools/2" && path != "/tools/3")
    );
    assert_eq!(
        body["messages"][2]["content"][0]["content"],
        json!([{"type": "tool_reference", "tool_name": "mcp__a__one"}])
    );
}

#[tokio::test]
async fn a_server_tool_is_sent_as_its_definition_and_its_blocks_come_back_unchanged() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;
    let mut req = conversation(1);
    let mut tools = req.tools.to_vec();
    tools.insert(
        1,
        ToolSpec::server(
            "WebSearch",
            json!({ "type": "web_search_20250305", "name": "web_search", "max_uses": 8 }),
        ),
    );
    req.tools = tools.into();
    let search = json!({ "query": "paris" });
    let results = json!([{ "type": "web_search_result", "url": "https://a.test", "encrypted_content": "EqgfCioI" }]);
    req.messages.push(
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::ServerToolUse {
                    id: "srvtoolu_1".into(),
                    name: "web_search".into(),
                    input: search.clone(),
                },
                ContentBlock::WebSearchToolResult {
                    tool_use_id: "srvtoolu_1".into(),
                    content: results.clone(),
                },
                ContentBlock::Text {
                    text: "Paris has 2 million people.".into(),
                },
            ],
        }
        .into(),
    );

    let bodies = sent_bodies(&provider, &server, vec![req]).await;

    let body: Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(body["tools"][1]["type"], "web_search_20250305");
    assert_eq!(body["tools"][1]["name"], "web_search");
    assert_eq!(body["tools"][1]["max_uses"], 8);
    // The tools are covered by the breakpoint that follows the system prompt.
    assert!(
        breakpoints_of(&bodies[0])
            .iter()
            .all(|(path, _)| !path.starts_with("/tools"))
    );
    let last = body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["content"][0]["type"], "server_tool_use");
    assert_eq!(last["content"][0]["input"], search);
    assert_eq!(last["content"][1]["type"], "web_search_tool_result");
    assert_eq!(last["content"][1]["content"], results);
}

#[test]
fn a_journaled_tool_result_with_a_string_content_still_reads() {
    let old = r#"{"type":"tool_result","tool_use_id":"toolu_1","content":"fn main() {}","is_error":false}"#;
    let block: ContentBlock = serde_json::from_str(old).unwrap();
    assert_eq!(
        block,
        ContentBlock::ToolResult {
            tool_use_id: "toolu_1".into(),
            content: "fn main() {}".into(),
            is_error: false,
        }
    );
    assert_eq!(serde_json::to_string(&block).unwrap(), old);
    let blocks = r#"{"type":"tool_result","tool_use_id":"toolu_1","content":[{"type":"tool_reference","tool_name":"mcp__a__one"}],"is_error":false}"#;
    let block: ContentBlock = serde_json::from_str(blocks).unwrap();
    assert_eq!(serde_json::to_string(&block).unwrap(), blocks);
}

#[tokio::test]
async fn the_tail_point_skips_thinking_blocks() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;
    let mut req = conversation(1);
    req.messages.truncate(1);
    req.messages.push(
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text {
                    text: "done".into(),
                },
                ContentBlock::Thinking {
                    thinking: "hm".into(),
                    signature: "sig".into(),
                },
            ],
        }
        .into(),
    );

    let bodies = sent_bodies(&provider, &server, vec![req]).await;

    let paths: Vec<_> = breakpoints_of(&bodies[0])
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(paths, ["/messages/0/content/0", "/messages/1/content/0"]);
}

#[tokio::test]
async fn api_key_requests_cache_the_system_as_a_block() {
    let server = TestServer::start(vec![Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    config
        .tmrw_auth
        .save_api_key(&Secret::new("sk-ant-api03-OPT-IN"))
        .unwrap();
    let provider = AnthropicProvider::with_config(config);

    let bodies = sent_bodies(&provider, &server, vec![conversation(1)]).await;

    let one_hour = json!({"type": "ephemeral", "ttl": "1h"});
    assert_eq!(
        breakpoints_of(&bodies[0]),
        vec![
            (
                "/messages/0/content/0".to_owned(),
                json!({"type": "ephemeral", "ttl": "5m"})
            ),
            (
                "/messages/2/content/0".to_owned(),
                json!({"type": "ephemeral", "ttl": "5m"})
            ),
            ("/system/0".to_owned(), one_hour),
        ]
    );
}

/// `conversation(1)` whose first message opens with a frozen context block.
fn with_frozen_context() -> Request {
    let mut req = conversation(1);
    let mut messages: Vec<SharedMessage> = req.messages.iter().cloned().collect();
    messages[0] = Message {
        role: Role::User,
        content: vec![
            ContentBlock::Text {
                text: "<system-reminder>project</system-reminder>".into(),
            },
            ContentBlock::Text {
                text: "Weather in Paris?".into(),
            },
        ],
    }
    .into();
    req.messages = messages.into();
    req.frozen_head = true;
    req
}

#[tokio::test]
async fn a_frozen_context_carries_a_1h_breakpoint_after_the_moved_system_prompt() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;

    let bodies = sent_bodies(&provider, &server, vec![with_frozen_context()]).await;

    let one_hour = json!({"type": "ephemeral", "ttl": "1h"});
    assert_eq!(
        breakpoints_of(&bodies[0]),
        vec![
            ("/messages/0/content/0".to_owned(), one_hour.clone()),
            ("/messages/0/content/1".to_owned(), one_hour),
            (
                "/messages/0/content/2".to_owned(),
                json!({"type": "ephemeral", "ttl": "5m"})
            ),
            (
                "/messages/2/content/0".to_owned(),
                json!({"type": "ephemeral", "ttl": "5m"})
            ),
        ]
    );
    let body: Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(body["messages"][0]["content"][0]["text"], "Be brief.\n\n");
    assert_eq!(
        body["messages"][0]["content"][1]["text"],
        "<system-reminder>project</system-reminder>"
    );
    assert_eq!(
        body["messages"][0]["content"][2]["cache_control"]["ttl"], "5m",
        "the end of the previous turn"
    );
}

#[tokio::test]
async fn an_api_key_request_puts_the_frozen_context_between_the_system_and_the_history() {
    let server = TestServer::start(vec![Reply::sse(TOOLS_SSE), Reply::sse(TOOLS_SSE)]).await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    config
        .tmrw_auth
        .save_api_key(&Secret::new("sk-ant-api03-OPT-IN"))
        .unwrap();
    let provider = AnthropicProvider::with_config(config);

    let bodies = sent_bodies(
        &provider,
        &server,
        vec![with_frozen_context(), {
            let mut next = with_frozen_context();
            next.messages.push(
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text { text: "ok".into() }],
                }
                .into(),
            );
            next
        }],
    )
    .await;

    let one_hour = json!({"type": "ephemeral", "ttl": "1h"});
    assert_eq!(
        breakpoints_of(&bodies[0]),
        vec![
            ("/messages/0/content/0".to_owned(), one_hour.clone()),
            (
                "/messages/0/content/1".to_owned(),
                json!({"type": "ephemeral", "ttl": "5m"})
            ),
            (
                "/messages/2/content/0".to_owned(),
                json!({"type": "ephemeral", "ttl": "5m"})
            ),
            ("/system/0".to_owned(), one_hour),
        ]
    );
    // The frozen context goes out with the same bytes at the next request.
    let head = |body: &String| {
        let body: Value = serde_json::from_str(body).unwrap();
        serde_json::to_string(&body["messages"][0]["content"][0]).unwrap()
    };
    assert_eq!(head(&bodies[0]), head(&bodies[1]));
}

/// The entries of a prompt cache a body reads or writes: for every breakpoint, its lifetime and
/// what the API keys the entry on, the tools, the system and the messages up to the block that
/// carries it, in the order the API reads them.
fn cached_prefixes(body: &str) -> Vec<(String, String)> {
    let body: Value = serde_json::from_str(body).unwrap();
    let mut read = String::new();
    let mut entries = Vec::new();
    let mut add = |block: &Value| {
        read.push_str(&block.to_string());
        if let Some(ttl) = block["cache_control"]["ttl"].as_str() {
            entries.push((ttl.to_owned(), read.clone()));
        }
    };
    for tool in body["tools"].as_array().into_iter().flatten() {
        add(tool);
    }
    for block in body["system"].as_array().into_iter().flatten() {
        add(block);
    }
    for message in body["messages"].as_array().into_iter().flatten() {
        add(&message["role"]);
        for block in message["content"].as_array().into_iter().flatten() {
            add(block);
        }
    }
    entries
}

/// A first prompt as the core sends it: the frozen project context, the environment, the `role`
/// of a subagent, then the prompt.
fn opening(role: Option<&str>, prompt: &str) -> Request {
    let mut req = conversation(0);
    let content = [
        "<system-reminder>project</system-reminder>",
        "<system-reminder>\n# environment\nWorking directory: /work\n</system-reminder>\n",
    ]
    .into_iter()
    .chain(role)
    .chain([prompt])
    .map(|text| ContentBlock::Text { text: text.into() })
    .collect();
    req.messages = vec![
        Message {
            role: Role::User,
            content,
        }
        .into(),
    ]
    .into();
    req.frozen_head = true;
    req
}

#[tokio::test]
async fn a_subagent_reads_from_the_cache_the_prefix_its_parent_wrote() {
    for oauth in [true, false] {
        let server = TestServer::start(vec![Reply::sse(TOOLS_SSE), Reply::sse(TOOLS_SSE)]).await;
        let dir = TempDir::new();
        let config = config(&server, &dir);
        match oauth {
            true => write_fork(&config, "fork-access", "fork-refresh", FAR, 0o600),
            false => config
                .tmrw_auth
                .save_api_key(&Secret::new("sk-ant-api03-OPT-IN"))
                .unwrap(),
        }
        let provider = AnthropicProvider::with_config(config);
        let role = "<system-reminder>\n# role\nYou review code.\n</system-reminder>\n";

        let bodies = sent_bodies(
            &provider,
            &server,
            vec![
                opening(None, "Weather in Paris?"),
                opening(Some(role), "Review src."),
            ],
        )
        .await;

        let long = |body: &String| {
            cached_prefixes(body)
                .into_iter()
                .filter(|(ttl, _)| ttl == "1h")
                .map(|(_, prefix)| prefix)
                .collect::<Vec<_>>()
        };
        let (parent, child) = (long(&bodies[0]), long(&bodies[1]));
        // The end of the system and the frozen context: both written by the parent.
        assert_eq!(child.len(), 2, "oauth: {oauth}");
        assert_eq!(child, parent, "oauth: {oauth}");
        let last = |body: &String| cached_prefixes(body).pop().unwrap();
        assert_eq!(last(&bodies[1]).0, "5m");
        assert_ne!(last(&bodies[0]), last(&bodies[1]));
    }
}

#[tokio::test]
async fn a_request_without_a_frozen_context_has_no_extra_breakpoint() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;
    let mut req = with_frozen_context();
    req.frozen_head = false;

    let bodies = sent_bodies(&provider, &server, vec![req]).await;

    assert_eq!(breakpoints_of(&bodies[0]).len(), 3);
}

#[tokio::test]
async fn a_pasted_image_goes_out_as_a_base64_image_block_before_the_text() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;

    let bodies = sent_bodies(
        &provider,
        &server,
        vec![common::pasted("claude-sonnet-4-5")],
    )
    .await;

    let body: Value = serde_json::from_str(&bodies[0]).unwrap();
    // An OAuth request carries the system prompt in its first block.
    let blocks = &body["messages"][0]["content"];
    assert_eq!(blocks[0]["text"], "Be brief.\n\n");
    assert_eq!(
        blocks[1],
        json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": "image/png",
                "data": common::picture_base64(),
            },
        })
    );
    assert_eq!(blocks[2]["text"], "What is this?");
    assert!(provider.capabilities("claude-sonnet-4-5").images);
}

fn clearing() -> ServerClearing {
    ServerClearing {
        tool_uses: Some(ToolUseClearing {
            trigger_tokens: 100_000,
            clear_at_least: 20_000,
            keep: 3,
            exclude_tools: vec!["TodoWrite".into()],
        }),
        thinking: Some(ThinkingKeep::All),
    }
}

/// A request that asks for the clearing and the compaction of the API.
fn managed(turns: usize) -> Request {
    Request {
        model: "claude-opus-5-5".into(),
        compaction: Compaction::Threshold(900_000),
        clearing: clearing(),
        ..conversation(turns)
    }
}

fn betas(sent: &common::Recorded) -> Vec<String> {
    sent.headers
        .get("anthropic-beta")
        .map(|betas| betas.split(',').map(str::to_owned).collect())
        .unwrap_or_default()
}

fn edits(sent: &common::Recorded) -> Vec<String> {
    let body: Value = serde_json::from_str(&sent.body).unwrap();
    body["context_management"]["edits"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|edit| edit["type"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_request_asks_for_the_clearing_and_the_compaction_with_their_betas() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::sse(TOOLS_SSE)]).await;

    let events: Vec<_> = provider.stream(managed(2)).collect().await;

    assert!(events.iter().all(Result::is_ok), "{events:?}");
    let sent = &server.requests()[0];
    assert_eq!(
        edits(sent),
        [
            "clear_thinking_20251015",
            "clear_tool_uses_20250919",
            "compact_20260112"
        ]
    );
    let betas = betas(sent);
    for beta in ["context-management-2025-06-27", "compact-2026-01-12"] {
        assert!(betas.iter().any(|sent| sent == beta), "{beta}: {betas:?}");
    }
}

#[tokio::test]
async fn a_server_edit_leaves_the_messages_and_the_prefix_as_they_were() {
    let (server, _dir, provider) =
        with_fork_login(vec![Reply::sse(TOOLS_SSE), Reply::sse(TOOLS_SSE)]).await;
    let plain = Request {
        compaction: Compaction::Off,
        clearing: ServerClearing::default(),
        ..managed(3)
    };

    let bodies = sent_bodies(&provider, &server, vec![plain, managed(3)]).await;

    let (before, after): (Value, Value) = (
        serde_json::from_str(&bodies[0]).unwrap(),
        serde_json::from_str(&bodies[1]).unwrap(),
    );
    for part in ["messages", "system", "tools", "thinking"] {
        assert_eq!(before[part], after[part], "{part}");
    }
    assert!(before.get("context_management").is_none());
}

#[tokio::test]
async fn a_refused_beta_header_falls_back_without_the_beta_and_without_an_error() {
    let (server, _dir, provider) = with_fork_login(vec![
        Reply::api_error(
            400,
            "invalid_request_error",
            "Unexpected value(s) `compact-2026-01-12` for the `anthropic-beta` header",
        ),
        Reply::sse(TOOLS_SSE),
        Reply::sse(TOOLS_SSE),
    ])
    .await;

    let first: Vec<_> = provider.stream(managed(2)).collect().await;
    let second: Vec<_> = provider.stream(managed(2)).collect().await;

    for events in [&first, &second] {
        assert!(events.iter().all(Result::is_ok), "{events:?}");
        assert!(matches!(
            events.last(),
            Some(Ok(StreamEvent::MessageDone { .. }))
        ));
        let declined: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Ok(StreamEvent::Declined { feature }) => Some(*feature),
                _ => None,
            })
            .collect();
        assert_eq!(declined, [Feature::Compaction]);
    }
    let sent = server.requests();
    assert_eq!(sent.len(), 3, "the refusal is learned once");
    assert_eq!(edits(&sent[0]).len(), 3);
    for after in &sent[1..] {
        assert_eq!(
            edits(after),
            ["clear_thinking_20251015", "clear_tool_uses_20250919"]
        );
        assert!(!betas(after).iter().any(|beta| beta.starts_with("compact-")));
        assert!(
            betas(after)
                .iter()
                .any(|beta| beta == "context-management-2025-06-27")
        );
    }
    assert!(
        !provider
            .capabilities("claude-opus-5-5")
            .threshold_compaction
    );
    assert!(provider.capabilities("claude-opus-5-5").server_clearing);
}

#[tokio::test]
async fn a_request_refused_for_another_reason_still_fails() {
    let (server, _dir, provider) = with_fork_login(vec![Reply::api_error(
        400,
        "invalid_request_error",
        "max_tokens: must be greater than zero",
    )])
    .await;

    let events: Vec<_> = provider.stream(managed(1)).collect().await;

    assert!(matches!(
        events.last(),
        Some(Err(error)) if error.kind == ErrorKind::InvalidRequest
    ));
    assert_eq!(server.requests().len(), 1);
    assert!(
        provider
            .capabilities("claude-opus-5-5")
            .threshold_compaction
    );
}

#[tokio::test]
async fn a_compaction_block_the_api_wrote_goes_back_as_it_came() {
    let compacted = [
        r#"event: message_start"#,
        r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":60000,"output_tokens":1}}}"#,
        "",
        r#"event: content_block_start"#,
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":null}}"#,
        "",
        r#"event: content_block_delta"#,
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"compaction_delta","content":"Summary."}}"#,
        "",
        r#"event: content_block_stop"#,
        r#"data: {"type":"content_block_stop","index":0}"#,
        "",
        r#"event: content_block_start"#,
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
        "",
        r#"event: content_block_delta"#,
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"On it."}}"#,
        "",
        r#"event: content_block_stop"#,
        r#"data: {"type":"content_block_stop","index":1}"#,
        "",
        r#"event: message_delta"#,
        r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}"#,
        "",
        r#"event: message_stop"#,
        r#"data: {"type":"message_stop"}"#,
        "",
        "",
    ]
    .join("\n");
    let (server, _dir, provider) =
        with_fork_login(vec![Reply::sse(&compacted), Reply::sse(TOOLS_SSE)]).await;

    let events: Vec<_> = provider.stream(managed(1)).collect().await;
    let Some(Ok(StreamEvent::MessageDone { message, .. })) = events.last() else {
        panic!("no message: {events:?}");
    };
    let mut next = managed(1);
    next.messages.push(message.clone().into());
    next.messages.push(
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "go".into() }],
        }
        .into(),
    );
    let _: Vec<_> = provider.stream(next).collect().await;

    let body: Value = serde_json::from_str(&server.requests()[1].body).unwrap();
    let sent = &body["messages"].as_array().unwrap()[3];
    assert_eq!(sent["role"], "assistant");
    // The block goes back as it came, with the breakpoint of the summary the next turns read.
    assert_eq!(
        sent["content"][0],
        json!({
            "type": "compaction",
            "content": "Summary.",
            "cache_control": { "type": "ephemeral", "ttl": "5m" },
        })
    );
    assert_eq!(sent["content"][1]["text"], "On it.");
}
