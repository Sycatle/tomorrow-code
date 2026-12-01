//! The Gemini adapter against a local fake server. `fixtures/gemini_*.sse` are real recordings of
//! `streamGenerateContent` (from the opencode fork's `packages/llm` recordings). Everything else is
//! written by hand from the documented shapes: the thinking stream with its signatures, the error
//! bodies (quota per day, per minute, overloaded, invalid key), the Code Assist wrapper and its
//! `loadCodeAssist` answer, and the Gemini CLI credentials file. Nothing here reaches the network,
//! and the adapter has not been run against the real API.

mod common;

use common::{FAR, Reply, TempDir, TestServer, fixture_text, now_ms, request, write_json};
use futures::StreamExt;
use serde_json::{Value, json};
use std::time::Duration;
use tmrw_provider::{
    Account, AccountPlan, AccountRegistry, AuthStore, CacheMode, ContentBlock, Effort, ErrorKind,
    GEMINI, GeminiConfig, GeminiProvider, Message, Method, Provider, ProviderError, Request,
    ResultBlock, Role, Secret, Source, StopReason, StreamEvent, TokenState, ToolContent, ToolSpec,
    Usage, import_account, login_account_api_key_for,
};

type Events = Vec<Result<StreamEvent, ProviderError>>;

fn config(server: &TestServer, dir: &TempDir) -> GeminiConfig {
    GeminiConfig {
        api_base_url: server.url.clone(),
        code_assist_url: server.url.clone(),
        token_url: format!("{}/token", server.url),
        oauth_client_id: "client-id".into(),
        oauth_client_secret: "client-secret".into(),
        tmrw_auth: AuthStore::gemini(dir.join("tmrw/auth.json")),
        gemini_cli_path: dir.join("gemini/oauth_creds.json"),
        accounts: None,
        project: None,
        onboard_poll: Duration::from_millis(10),
        onboard_timeout: Duration::from_millis(500),
    }
}

/// A provider with an API key in tmrw's own auth file.
fn keyed(server: &TestServer, dir: &TempDir) -> GeminiProvider {
    let config = config(server, dir);
    config
        .tmrw_auth
        .save_api_key(&Secret::new("AIza-test-key"))
        .unwrap();
    GeminiProvider::with_config(config)
}

fn write_cli_login(config: &GeminiConfig, access: &str, expiry_ms: u64) {
    write_json(
        &config.gemini_cli_path,
        &json!({
            "access_token": access,
            "refresh_token": "1//refresh-old",
            "scope": "https://www.googleapis.com/auth/cloud-platform",
            "token_type": "Bearer",
            "id_token": "id.token.keep",
            "expiry_date": expiry_ms,
        }),
        0o600,
    );
}

fn gemini() -> Request {
    Request {
        model: "gemini-2.5-flash".into(),
        ..request()
    }
}

async fn run(provider: &GeminiProvider, request: Request) -> Events {
    provider.stream(request).collect().await
}

fn done(events: &Events) -> (&Message, &Usage, &StopReason) {
    match events.last() {
        Some(Ok(StreamEvent::MessageDone {
            message,
            usage,
            stop_reason,
        })) => (message, usage, stop_reason),
        other => panic!("the stream did not end with a message: {other:?}"),
    }
}

fn error(events: &Events) -> &ProviderError {
    events
        .iter()
        .find_map(|event| event.as_ref().err())
        .expect("an error")
}

fn sent(server: &TestServer) -> (String, Value, std::collections::HashMap<String, String>) {
    let recorded = server.requests().pop().expect("a request");
    (
        recorded.path,
        serde_json::from_str(&recorded.body).unwrap(),
        recorded.headers,
    )
}

/// SSE events from JSON values, the way the API frames them.
fn sse(events: &[Value]) -> Reply {
    Reply::sse(
        &events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect::<String>(),
    )
}

fn part_event(parts: Value, finish: Option<&str>, usage: Option<Value>) -> Value {
    let mut event = json!({ "candidates": [{ "content": { "role": "model", "parts": parts } }] });
    if let Some(finish) = finish {
        event["candidates"][0]["finishReason"] = finish.into();
    }
    if let Some(usage) = usage {
        event["usageMetadata"] = usage;
    }
    event
}

fn google_error(status: u16, name: &str, message: &str, details: Value) -> Reply {
    Reply::json(
        status,
        &json!({ "error": {
            "code": status,
            "message": message,
            "status": name,
            "details": details,
        } })
        .to_string(),
    )
}

fn quota_failure(quota_id: &str, value: &str) -> Value {
    json!({
        "@type": "type.googleapis.com/google.rpc.QuotaFailure",
        "violations": [{
            "quotaMetric": "generativelanguage.googleapis.com/generate_content_free_tier_requests",
            "quotaId": quota_id,
            "quotaValue": value,
        }],
    })
}

fn weather_tool() -> ToolSpec {
    ToolSpec {
        name: "get_weather".into(),
        description: "Weather of a city".into(),
        input_schema: json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
            "additionalProperties": false,
        }),
        defer_loading: false,
    }
}

#[tokio::test]
async fn a_text_turn_goes_to_the_api_with_the_key_header_and_counts_thinking_as_output() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("gemini_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);

    let events = run(&provider, gemini()).await;

    let deltas: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::TextDelta { text }) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, ["Hello!"]);
    let (message, usage, stop) = done(&events);
    assert_eq!(
        message.content,
        [ContentBlock::Text {
            text: "Hello!".into()
        }]
    );
    // 2 tokens of answer and 16 of thinking, which Gemini bills as output.
    assert_eq!((usage.input_tokens, usage.output_tokens), (11, 18));
    assert_eq!(*stop, StopReason::EndTurn);

    let (path, body, headers) = sent(&server);
    assert_eq!(
        path,
        "/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
    );
    assert_eq!(headers["x-goog-api-key"], "AIza-test-key");
    assert!(!headers.contains_key("authorization"));
    assert_eq!(body["systemInstruction"]["parts"][0]["text"], "Be brief.");
    assert_eq!(body["contents"][0]["role"], "user");
    assert_eq!(body["contents"][0]["parts"][0]["text"], "Weather in Paris?");
    assert_eq!(body["generationConfig"]["maxOutputTokens"], 1024);
    assert_eq!(
        body["generationConfig"]["thinkingConfig"],
        json!({ "includeThoughts": true })
    );
    assert!(body.get("tools").is_none());
}

#[tokio::test]
async fn a_function_call_comes_back_with_its_signature_and_the_result_is_sent_by_name() {
    let server = TestServer::start(vec![
        Reply::sse(&fixture_text("gemini_tool_call.sse")),
        Reply::sse(&fixture_text("gemini_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);
    let mut asked = Request {
        tools: vec![weather_tool()].into(),
        ..gemini()
    };

    let events = run(&provider, asked.clone()).await;

    let (message, _, stop) = done(&events);
    assert_eq!(*stop, StopReason::ToolUse);
    // The signature the model put on its call is kept in front of the call.
    let [
        ContentBlock::Thinking {
            thinking,
            signature,
        },
        ContentBlock::ToolUse { id, name, input },
    ] = message.content.as_slice()
    else {
        panic!("unexpected content: {:?}", message.content);
    };
    assert!(thinking.is_empty());
    assert!(signature.starts_with("gemini-signature:CiQBDDnW"));
    assert!(id.starts_with("call_"));
    assert_eq!(
        (name.as_str(), input),
        ("get_weather", &json!({"city": "Paris"}))
    );
    let (_, first, _) = sent(&server);
    assert_eq!(
        first["tools"][0]["functionDeclarations"][0],
        json!({
            "name": "get_weather",
            "description": "Weather of a city",
            "parameters": {
                "type": "object",
                "required": ["city"],
                "properties": { "city": { "type": "string" } },
            },
        })
    );

    asked.messages.push(message.clone().into());
    asked.messages.push(
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: ToolContent::Text("18 C, sunny".into()),
                is_error: false,
            }],
        }
        .into(),
    );
    done(&run(&provider, asked).await);

    let (_, second, _) = sent(&server);
    let contents = second["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 3);
    assert_eq!(contents[1]["role"], "model");
    assert_eq!(
        contents[1]["parts"][0]["functionCall"],
        json!({ "name": "get_weather", "args": { "city": "Paris" } })
    );
    assert!(
        contents[1]["parts"][0]["thoughtSignature"]
            .as_str()
            .unwrap()
            .starts_with("CiQBDDnW")
    );
    assert_eq!(contents[2]["role"], "user");
    assert_eq!(
        contents[2]["parts"][0]["functionResponse"],
        json!({ "name": "get_weather", "response": { "output": "18 C, sunny" } })
    );
}

#[tokio::test]
async fn cached_tokens_are_counted_apart_from_the_input() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("gemini_cached.sse"))]).await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);

    let events = run(&provider, gemini()).await;

    let (_, usage, _) = done(&events);
    assert_eq!(usage.input_tokens, 100);
    assert_eq!(usage.cache_read_input_tokens, 1100);
    assert_eq!(usage.output_tokens, 2);
}

#[tokio::test]
async fn thoughts_stream_and_their_signatures_go_back_where_they_came_from() {
    let server = TestServer::start(vec![
        sse(&[
            part_event(
                json!([{ "text": "Let me think", "thought": true }]),
                None,
                None,
            ),
            part_event(json!([{ "text": " about it.", "thought": true }]), None, None),
            part_event(json!([{ "text": "The answer" }]), None, None),
            part_event(
                json!([{ "text": " is 4.", "thoughtSignature": "SIG-TEXT" }]),
                Some("STOP"),
                Some(json!({ "promptTokenCount": 30, "candidatesTokenCount": 5, "thoughtsTokenCount": 7 })),
            ),
        ]),
        Reply::sse(&fixture_text("gemini_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);
    let mut asked = gemini();

    let events = run(&provider, asked.clone()).await;

    let thinking: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::ThinkingDelta { text }) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thinking, ["Let me think", " about it."]);
    let (message, usage, _) = done(&events);
    assert_eq!(
        message.content,
        [
            ContentBlock::Thinking {
                thinking: "Let me think about it.".into(),
                signature: String::new(),
            },
            ContentBlock::Text {
                text: "The answer".into()
            },
            ContentBlock::Thinking {
                thinking: String::new(),
                signature: "gemini-signature:SIG-TEXT".into(),
            },
            ContentBlock::Text {
                text: " is 4.".into()
            },
        ]
    );
    assert_eq!((usage.input_tokens, usage.output_tokens), (30, 12));
    server.requests();

    asked.messages.push(message.clone().into());
    asked.messages.push(
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "And 5?".into(),
            }],
        }
        .into(),
    );
    done(&run(&provider, asked).await);

    let (_, body, _) = sent(&server);
    // The thought that came with no signature is not sent back; the signature goes on the text
    // it came with, which is not merged into the text before it.
    assert_eq!(
        body["contents"][1]["parts"],
        json!([
            { "text": "The answer" },
            { "text": " is 4.", "thoughtSignature": "SIG-TEXT" },
        ])
    );
}

#[tokio::test]
async fn gemini_3_gets_the_placeholder_signature_for_a_call_nobody_signed() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("gemini_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);
    let asked = Request {
        model: "gemini-3-pro-preview".into(),
        effort: Some(Effort::Low),
        messages: vec![
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: "go".into() }],
            }
            .into(),
            // A call made by another model: no Gemini signature in the history.
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking {
                        thinking: "anthropic thoughts".into(),
                        signature: "sig-from-claude".into(),
                    },
                    ContentBlock::ToolUse {
                        id: "toolu_1".into(),
                        name: "get_weather".into(),
                        input: json!({ "city": "Paris" }),
                    },
                ],
            }
            .into(),
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "toolu_1".into(),
                    content: ToolContent::Text("nope".into()),
                    is_error: true,
                }],
            }
            .into(),
        ]
        .into(),
        ..request()
    };

    done(&run(&provider, asked).await);

    let (_, body, _) = sent(&server);
    assert_eq!(
        body["contents"][1]["parts"],
        json!([{
            "functionCall": { "name": "get_weather", "args": { "city": "Paris" } },
            "thoughtSignature": "skip_thought_signature_validator",
        }])
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["response"],
        json!({ "error": "nope" })
    );
    assert_eq!(
        body["generationConfig"]["thinkingConfig"],
        json!({ "includeThoughts": true, "thinkingLevel": "low" })
    );
}

#[tokio::test]
async fn a_deferred_tool_is_sent_once_a_tool_reference_named_it() {
    let server = TestServer::start(vec![
        Reply::sse(&fixture_text("gemini_text.sse")),
        Reply::sse(&fixture_text("gemini_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);
    let deferred = ToolSpec {
        defer_loading: true,
        ..weather_tool()
    };
    let mut asked = Request {
        tools: vec![deferred].into(),
        ..gemini()
    };

    done(&run(&provider, asked.clone()).await);
    assert!(sent(&server).1.get("tools").is_none());

    asked.messages.push(
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "t1".into(),
                name: "ToolSearch".into(),
                input: json!({}),
            }],
        }
        .into(),
    );
    asked.messages.push(
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t1".into(),
                content: ToolContent::Blocks(vec![ResultBlock::ToolReference {
                    tool_name: "get_weather".into(),
                }]),
                is_error: false,
            }],
        }
        .into(),
    );
    done(&run(&provider, asked).await);
    assert_eq!(
        sent(&server).1["tools"][0]["functionDeclarations"][0]["name"],
        "get_weather"
    );
}

#[tokio::test]
async fn safety_blocks_and_token_limits_end_the_turn_as_the_api_says() {
    let server = TestServer::start(vec![
        sse(&[part_event(
            json!([{ "text": "cut" }]),
            Some("MAX_TOKENS"),
            None,
        )]),
        sse(&[part_event(json!([]), Some("SAFETY"), None)]),
        sse(&[json!({ "promptFeedback": { "blockReason": "PROHIBITED_CONTENT" } })]),
        sse(&[part_event(json!([]), Some("MALFORMED_FUNCTION_CALL"), None)]),
    ])
    .await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);

    let stops: Vec<_> = futures::stream::iter(0..3)
        .then(|_| async { run(&provider, gemini()).await })
        .map(|events| done(&events).2.clone())
        .collect()
        .await;
    assert_eq!(
        stops,
        [
            StopReason::MaxTokens,
            StopReason::Refusal,
            StopReason::Refusal
        ]
    );
    let events = run(&provider, gemini()).await;
    assert_eq!(error(&events).kind, ErrorKind::Server);
}

#[tokio::test]
async fn every_finish_reason_the_api_documents_has_a_meaning_and_an_unknown_one_is_an_error() {
    let refusals = [
        "PUP_LIMITED_DISABLED",
        "ESCALATION",
        "IMAGE_PROHIBITED_CONTENT",
        "IMAGE_RECITATION",
    ];
    let failures = [
        "MISSING_THOUGHT_SIGNATURE",
        "MALFORMED_RESPONSE",
        "UNEXPECTED_TOOL_CALL",
        "SOMETHING_NEW",
    ];
    let server = TestServer::start(
        refusals
            .iter()
            .chain(&failures)
            .chain(&["CONTINUATION", "OTHER"])
            .map(|reason| sse(&[part_event(json!([{ "text": "x" }]), Some(reason), None)]))
            .collect(),
    )
    .await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);

    for reason in refusals {
        let events = run(&provider, gemini()).await;
        assert_eq!(*done(&events).2, StopReason::Refusal, "{reason}");
    }
    for reason in failures {
        let events = run(&provider, gemini()).await;
        let failure = error(&events);
        assert_eq!(failure.kind, ErrorKind::Server, "{reason}");
        assert!(failure.message.contains(reason), "{}", failure.message);
    }
    let events = run(&provider, gemini()).await;
    assert_eq!(*done(&events).2, StopReason::MaxTokens);
    let events = run(&provider, gemini()).await;
    assert_eq!(*done(&events).2, StopReason::EndTurn);
}

#[tokio::test]
async fn http_errors_are_typed_and_a_quota_per_day_is_told_from_one_per_minute() {
    let server = TestServer::start(vec![
        google_error(
            429,
            "RESOURCE_EXHAUSTED",
            "You exceeded your current quota.",
            json!([quota_failure("GenerateRequestsPerDayPerProjectPerModel-FreeTier", "20")]),
        ),
        google_error(
            429,
            "RESOURCE_EXHAUSTED",
            "You exceeded your current quota.",
            json!([
                quota_failure("GenerateRequestsPerMinutePerProjectPerModel-FreeTier", "5"),
                { "@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "37s" },
            ]),
        ),
        google_error(503, "UNAVAILABLE", "The model is overloaded.", json!([])),
        google_error(
            400,
            "INVALID_ARGUMENT",
            "API key not valid. Please pass a valid API key.",
            json!([{ "@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "API_KEY_INVALID" }]),
        ),
        google_error(404, "NOT_FOUND", "models/gemini-9 is not found", json!([])),
        google_error(500, "INTERNAL", "Internal error", json!([])),
        google_error(403, "PERMISSION_DENIED", "The caller does not have permission", json!([])),
    ])
    .await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);

    let mut kinds = Vec::new();
    for _ in 0..7 {
        let events = run(&provider, gemini()).await;
        kinds.push(error(&events).kind);
    }
    assert_eq!(
        kinds,
        [
            ErrorKind::QuotaExhausted,
            ErrorKind::RateLimited,
            ErrorKind::Overloaded,
            ErrorKind::Auth,
            ErrorKind::InvalidRequest,
            ErrorKind::Server,
            ErrorKind::Auth,
        ]
    );
}

#[tokio::test]
async fn an_error_in_the_stream_is_typed_like_the_http_one_and_a_cut_stream_is_a_network_error() {
    let server = TestServer::start(vec![
        sse(&[json!({ "error": {
            "code": 503, "message": "overloaded", "status": "UNAVAILABLE",
        } })]),
        sse(&[part_event(json!([{ "text": "half" }]), None, None)]),
    ])
    .await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);

    let events = run(&provider, gemini()).await;
    assert_eq!(error(&events).kind, ErrorKind::Overloaded);
    let events = run(&provider, gemini()).await;
    assert!(matches!(events[0], Ok(StreamEvent::TextDelta { .. })));
    assert_eq!(error(&events).kind, ErrorKind::Network);
}

fn key_account(dir: &TempDir, name: &str, key: &str) -> Account {
    let path = dir.join(&format!("{name}/auth.json"));
    AuthStore::gemini(&path)
        .save_api_key(&Secret::new(key))
        .unwrap();
    Account {
        provider: GEMINI.into(),
        name: name.into(),
        method: Method::ApiKey,
        source: Source::Tmrw,
        path,
        quota: None,
    }
}

async fn with_accounts(server: &TestServer, dir: &TempDir, accounts: &[Account]) -> GeminiProvider {
    let registry = AccountRegistry::new(dir.join("config/accounts.json"));
    registry
        .update(|known| {
            accounts
                .iter()
                .for_each(|account| known.upsert(account.clone()));
            Ok(())
        })
        .await
        .unwrap();
    let mut config = config(server, dir);
    config.accounts = AccountPlan::new(accounts.to_vec(), registry);
    GeminiProvider::with_config(config)
}

#[tokio::test]
async fn a_spent_daily_quota_moves_the_request_to_the_next_account_and_a_per_minute_one_does_not() {
    let server = TestServer::start(vec![
        google_error(
            429,
            "RESOURCE_EXHAUSTED",
            "You exceeded your current quota.",
            json!([quota_failure(
                "GenerateRequestsPerDayPerProjectPerModel-FreeTier",
                "20"
            )]),
        ),
        Reply::sse(&fixture_text("gemini_text.sse")),
        google_error(
            429,
            "RESOURCE_EXHAUSTED",
            "Too many requests.",
            json!([quota_failure(
                "GenerateRequestsPerMinutePerProjectPerModel-FreeTier",
                "5"
            )]),
        ),
    ])
    .await;
    let dir = TempDir::new();
    let (a, b) = (
        key_account(&dir, "a", "key-a"),
        key_account(&dir, "b", "key-b"),
    );
    let provider = with_accounts(&server, &dir, &[a, b]).await;

    let events = run(&provider, gemini()).await;
    done(&events);
    let keys: Vec<_> = server
        .requests()
        .iter()
        .map(|recorded| recorded.headers["x-goog-api-key"].clone())
        .collect();
    assert_eq!(keys, ["key-a", "key-b"]);
    let switches = common::switches(&events);
    assert_eq!(switches.len(), 1);
    assert_eq!(
        (switches[0].from.as_str(), switches[0].to.as_str()),
        ("a", "b")
    );
    assert!(switches[0].reason.contains("daily window exhausted"));

    // The next request starts at b, which now answers a transient 429: no move.
    let events = run(&provider, gemini()).await;
    assert_eq!(error(&events).kind, ErrorKind::RateLimited);
    assert_eq!(server.requests().len(), 1);
    assert!(common::switches(&events).is_empty());
}

#[tokio::test]
async fn a_google_login_talks_to_code_assist_with_a_project_and_unwraps_the_answers() {
    let wrapped = |event: Value| json!({ "response": event, "traceId": "t-1" });
    let server = TestServer::start(vec![
        Reply::json(
            200,
            &json!({
                "currentTier": { "id": "free-tier" },
                "cloudaicompanionProject": "proj-123",
            })
            .to_string(),
        ),
        sse(&[
            wrapped(part_event(json!([{ "text": "Hi" }]), None, None)),
            wrapped(part_event(
                json!([{ "text": "!" }]),
                Some("STOP"),
                Some(json!({ "promptTokenCount": 8, "candidatesTokenCount": 2 })),
            )),
        ]),
        sse(&[wrapped(part_event(
            json!([{ "text": "again" }]),
            Some("STOP"),
            None,
        ))]),
    ])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_cli_login(&config, "ya29.live", FAR);
    let provider = GeminiProvider::with_config(config);

    let events = run(&provider, gemini()).await;

    let (message, usage, _) = done(&events);
    assert_eq!(message.content, [ContentBlock::Text { text: "Hi!".into() }]);
    assert_eq!((usage.input_tokens, usage.output_tokens), (8, 2));
    let requests = server.requests();
    assert_eq!(requests[0].path, "/v1internal:loadCodeAssist");
    assert_eq!(requests[0].headers["authorization"], "Bearer ya29.live");
    assert_eq!(
        requests[1].path,
        "/v1internal:streamGenerateContent?alt=sse"
    );
    assert_eq!(requests[1].headers["authorization"], "Bearer ya29.live");
    assert!(!requests[1].headers.contains_key("x-goog-api-key"));
    let body: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(body["model"], "gemini-2.5-flash");
    assert_eq!(body["project"], "proj-123");
    assert!(!body["user_prompt_id"].as_str().unwrap().is_empty());
    assert_eq!(
        body["request"]["contents"][0]["parts"][0]["text"],
        "Weather in Paris?"
    );

    // The project is kept: the second request does not ask for it again.
    done(&run(&provider, gemini()).await);
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].path,
        "/v1internal:streamGenerateContent?alt=sse"
    );
}

#[tokio::test]
async fn an_expired_google_login_is_refreshed_into_the_file_it_came_from() {
    let server = TestServer::start(vec![
        Reply::json(
            200,
            &json!({ "access_token": "ya29.new", "expires_in": 3599, "token_type": "Bearer" })
                .to_string(),
        ),
        Reply::json(200, r#"{"currentTier":{"id":"standard-tier"}}"#),
        sse(&[part_event(json!([{ "text": "ok" }]), Some("STOP"), None)]),
    ])
    .await;
    let dir = TempDir::new();
    let mut config = config(&server, &dir);
    config.project = Some("proj-env".into());
    write_cli_login(&config, "ya29.stale", now_ms() - 1000);
    let path = config.gemini_cli_path.clone();
    let provider = GeminiProvider::with_config(config);

    done(&run(&provider, gemini()).await);

    let requests = server.requests();
    assert_eq!(requests[0].path, "/token");
    for expected in [
        "grant_type=refresh_token",
        "refresh_token=1%2F%2Frefresh-old",
        "client_id=client-id",
        "client_secret=client-secret",
    ] {
        assert!(requests[0].body.contains(expected), "{}", requests[0].body);
    }
    assert_eq!(requests[1].headers["authorization"], "Bearer ya29.new");
    // The configured project goes in loadCodeAssist, and is the one used: the login is onboarded
    // and the endpoint named none.
    assert_eq!(requests[1].path, "/v1internal:loadCodeAssist");
    let load: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(load["cloudaicompanionProject"], "proj-env");
    assert_eq!(load["metadata"]["duetProject"], "proj-env");
    assert_eq!(requests.len(), 3);
    let body: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(body["project"], "proj-env");
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(stored["access_token"], "ya29.new");
    assert_eq!(stored["refresh_token"], "1//refresh-old");
    assert_eq!(stored["id_token"], "id.token.keep");
    assert!(stored["expiry_date"].as_u64().unwrap() > now_ms() + 3_000_000);
    assert_eq!(common::mode(&path), 0o600);
}

#[tokio::test]
async fn a_refresh_google_refuses_is_an_auth_error_that_names_no_secret() {
    let server = TestServer::start(vec![Reply::json(
        400,
        r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked. 1//refresh-old"}"#,
    )])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_cli_login(&config, "ya29.stale", 1);
    let provider = GeminiProvider::with_config(config);

    let events = run(&provider, gemini()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::Auth);
    assert!(failure.message.contains("invalid_grant"));
    assert!(!failure.message.contains("1//refresh-old"));
}

#[tokio::test]
async fn a_google_quota_that_resets_in_hours_is_an_exhausted_quota() {
    let server = TestServer::start(vec![
        Reply::json(
            200,
            r#"{"currentTier":{"id":"free-tier"},"cloudaicompanionProject":"proj-123"}"#,
        ),
        google_error(
            429,
            "RESOURCE_EXHAUSTED",
            "You have exhausted your capacity on this model. Your quota will reset after 3h12m56s.",
            json!([]),
        ),
    ])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_cli_login(&config, "ya29.live", FAR);
    let provider = GeminiProvider::with_config(config);

    let events = run(&provider, gemini()).await;

    assert_eq!(error(&events).kind, ErrorKind::QuotaExhausted);
}

#[tokio::test]
async fn a_google_login_with_no_project_says_what_to_do() {
    let server = TestServer::start(vec![Reply::json(
        200,
        r#"{"currentTier":{"id":"free-tier"}}"#,
    )])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_cli_login(&config, "ya29.live", FAR);
    let provider = GeminiProvider::with_config(config);

    let events = run(&provider, gemini()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::Auth);
    assert!(failure.message.contains("GOOGLE_CLOUD_PROJECT"));
}

fn operation(done: bool, project: Option<&str>) -> Reply {
    let mut body = json!({ "name": "operations/op-1", "done": done });
    if let Some(project) = project {
        body["response"] = json!({ "cloudaicompanionProject": { "id": project } });
    }
    Reply::json(200, &body.to_string())
}

fn not_onboarded(tiers: Value) -> Reply {
    Reply::json(200, &json!({ "allowedTiers": tiers }).to_string())
}

/// A Google login against a fake endpoint that answers with `replies`, then one stream.
async fn onboarding(
    project: Option<&str>,
    mut replies: Vec<Reply>,
) -> (TestServer, GeminiProvider, TempDir) {
    replies.push(sse(&[part_event(
        json!([{ "text": "ok" }]),
        Some("STOP"),
        None,
    )]));
    let server = TestServer::start(replies).await;
    let dir = TempDir::new();
    let mut config = config(&server, &dir);
    config.project = project.map(Into::into);
    write_cli_login(&config, "ya29.live", FAR);
    // The directory goes with the login: it lives as long as the caller keeps it.
    (server, GeminiProvider::with_config(config), dir)
}

#[tokio::test]
async fn a_login_that_is_not_onboarded_joins_the_default_tier_and_waits_for_the_operation() {
    // The free tier runs on a project Google manages: the one in the request would be refused.
    let (server, provider, _dir) = onboarding(
        Some("my-proj"),
        vec![
            not_onboarded(json!([
                { "id": "standard-tier" },
                { "id": "free-tier", "isDefault": true },
            ])),
            operation(false, None),
            operation(false, None),
            operation(true, Some("managed-1")),
        ],
    )
    .await;

    done(&run(&provider, gemini()).await);

    let requests = server.requests();
    let paths: Vec<_> = requests
        .iter()
        .map(|request| request.path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "/v1internal:loadCodeAssist",
            "/v1internal:onboardUser",
            "/v1internal/operations/op-1",
            "/v1internal/operations/op-1",
            "/v1internal:streamGenerateContent?alt=sse",
        ]
    );
    let onboard: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(onboard["tierId"], "free-tier");
    assert!(onboard.get("cloudaicompanionProject").is_none());
    assert!(onboard["metadata"].get("duetProject").is_none());
    assert_eq!(onboard["metadata"]["pluginType"], "GEMINI");
    let body: Value = serde_json::from_str(&requests[4].body).unwrap();
    assert_eq!(body["project"], "managed-1");
}

#[tokio::test]
async fn a_paid_tier_is_onboarded_with_the_configured_project_and_falls_back_to_it() {
    let (server, provider, _dir) = onboarding(
        Some("my-proj"),
        vec![
            not_onboarded(json!([{ "id": "standard-tier", "isDefault": true }])),
            operation(true, None),
        ],
    )
    .await;

    done(&run(&provider, gemini()).await);

    let requests = server.requests();
    let onboard: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(onboard["tierId"], "standard-tier");
    assert_eq!(onboard["cloudaicompanionProject"], "my-proj");
    assert_eq!(onboard["metadata"]["duetProject"], "my-proj");
    let body: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(body["project"], "my-proj");
}

#[tokio::test]
async fn with_no_default_tier_the_legacy_tier_is_asked_and_an_ineligible_login_says_why() {
    let (server, provider, _dir) = onboarding(
        None,
        vec![
            Reply::json(
                200,
                r#"{"allowedTiers":[{"id":"standard-tier"}],"ineligibleTiers":[{"reasonMessage":"not available in your country"}]}"#,
            ),
            operation(true, None),
        ],
    )
    .await;

    let events = run(&provider, gemini()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::Auth);
    assert!(failure.message.contains("not available in your country"));
    let onboard: Value = serde_json::from_str(&server.requests()[1].body).unwrap();
    assert_eq!(onboard["tierId"], "legacy-tier");
}

#[tokio::test]
async fn an_onboarding_that_never_ends_is_given_up_on() {
    let mut replies = vec![
        not_onboarded(json!([{ "id": "free-tier", "isDefault": true }])),
        operation(false, None),
    ];
    replies.extend((0..200).map(|_| operation(false, None)));
    let (server, provider, _dir) = onboarding(None, replies).await;

    let events = run(&provider, gemini()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::Network);
    assert!(failure.message.contains("did not finish"));
    // Polled a few times, but not for ever.
    let polls = server.requests().len() - 2;
    assert!((1..200).contains(&polls), "{polls} polls");
}

#[tokio::test]
async fn a_project_number_is_refused_before_anything_is_sent() {
    let (server, provider, _dir) = onboarding(Some("123456789012"), vec![]).await;

    let events = run(&provider, gemini()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::Auth);
    assert!(failure.message.contains("numeric Project Number"));
    assert!(failure.message.contains("123456789012"));
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn google_quota_reasons_tell_a_spent_quota_from_a_rate_limit() {
    let info = |reason: &str| {
        json!({
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            "reason": reason,
            "domain": "cloudcode-pa.googleapis.com",
        })
    };
    let retry = |delay: &str| json!({ "@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": delay });
    let cases = [
        (
            json!([quota_failure("GenerateRequestsDailyPerProject", "50")]),
            ErrorKind::QuotaExhausted,
        ),
        (json!([info("QUOTA_EXHAUSTED")]), ErrorKind::QuotaExhausted),
        (
            json!([info("RATE_LIMIT_EXCEEDED"), retry("5s")]),
            ErrorKind::RateLimited,
        ),
        (json!([info("RATE_LIMIT_EXCEEDED")]), ErrorKind::RateLimited),
        (
            json!([info("RATE_LIMIT_EXCEEDED"), retry("2h")]),
            ErrorKind::QuotaExhausted,
        ),
    ];
    let server = TestServer::start(
        cases
            .iter()
            .map(|(details, _)| {
                google_error(
                    429,
                    "RESOURCE_EXHAUSTED",
                    "Resource exhausted.",
                    details.clone(),
                )
            })
            .collect(),
    )
    .await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);

    for (details, kind) in cases {
        let events = run(&provider, gemini()).await;
        assert_eq!(error(&events).kind, kind, "{details}");
    }
}

#[tokio::test]
async fn without_any_login_the_error_says_where_it_looked() {
    let server = TestServer::start(vec![]).await;
    let dir = TempDir::new();
    let provider = GeminiProvider::with_config(config(&server, &dir));

    let events = run(&provider, gemini()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::Auth);
    assert!(failure.message.contains("~/.gemini/oauth_creds.json"));
    assert!(failure.message.contains("--api-key"));
    assert!(server.requests().is_empty());
}

#[test]
fn capabilities_are_declared_by_model() {
    let provider = GeminiProvider::with_config(GeminiConfig::default());
    let flash = provider.capabilities("gemini-2.5-flash");
    assert_eq!(flash.cache, CacheMode::Automatic);
    assert!(flash.effort && flash.thinking);
    assert!(!flash.deferred_tools && !flash.server_tools && flash.images);
    assert!(!provider.capabilities("gemma-3-27b-it").images);
    assert_eq!(flash.max_context, 1_048_576);
    let four = provider.capabilities("gemini-4-carbon");
    assert_eq!(four.cache, CacheMode::Automatic);
    assert!(four.effort && four.thinking);
    let old = provider.capabilities("gemini-2.0-flash");
    assert_eq!(old.cache, CacheMode::None);
    assert!(!old.effort && !old.thinking);
    assert_eq!(
        provider.capabilities("gemini-1.5-pro").max_context,
        2_097_152
    );
}

#[test]
fn gemini_4_caches_by_itself_and_declares_what_a_call_must_add_to_be_cached() {
    let provider = GeminiProvider::with_config(GeminiConfig::default());
    let gemini4 = provider.capabilities("gemini-4-pro");
    assert_eq!(gemini4.cache, CacheMode::Automatic);
    assert_eq!(gemini4.min_cached_turn, 2_050);
    assert!(!gemini4.server_compaction);
    assert_eq!(
        provider.capabilities("gemini-2.5-flash").min_cached_turn,
        0,
        "no minimum is known for the others"
    );
}

#[test]
fn the_implicit_cache_takes_a_request_only_from_its_floor() {
    let provider = GeminiProvider::with_config(GeminiConfig::default());
    for (model, floor) in [
        ("gemini-4-pro", 4_096),
        ("gemini-3-pro-preview", 4_096),
        ("gemini-3-flash", 4_096),
        ("gemini-2.5-pro", 2_048),
        ("gemini-2.5-flash", 2_048),
        ("gemini-2.0-flash", 0),
    ] {
        assert_eq!(provider.capabilities(model).min_cacheable, floor, "{model}");
    }
}

#[tokio::test]
async fn a_gemini_cli_login_is_imported_and_an_api_key_account_lives_in_tmrws_own_file() {
    let dir = TempDir::new();
    let registry = AccountRegistry::new(dir.join("config/accounts.json"));
    let creds = dir.join("gemini/oauth_creds.json");
    write_json(
        &creds,
        &json!({
            "access_token": "ya29.x",
            "refresh_token": "1//r",
            "expiry_date": FAR,
        }),
        0o600,
    );

    let imported = import_account(&registry, GEMINI, Source::GeminiCli, &creds, "personal")
        .await
        .unwrap();

    assert_eq!(imported.account.method, Method::Oauth);
    assert_eq!(imported.account.source, Source::GeminiCli);
    assert_eq!(imported.account.path, creds);
    assert!(matches!(
        imported.account.token_state(),
        TokenState::Valid(_)
    ));

    let accounts = dir.join("accounts");
    let keyed = login_account_api_key_for(&registry, GEMINI, &accounts, "billing", || {
        Ok("AIza-key\n".into())
    })
    .await
    .unwrap();
    assert_eq!(keyed.path, accounts.join("gemini/billing.json"));
    assert_eq!(keyed.token_state(), TokenState::ApiKey);
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(&keyed.path).unwrap()).unwrap();
    assert_eq!(stored["gemini"]["type"], "api");
    assert_eq!(common::mode(&keyed.path), 0o600);
}

#[tokio::test]
async fn a_pasted_image_goes_out_as_inline_data() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("gemini_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = keyed(&server, &dir);

    done(&run(&provider, common::pasted("gemini-2.5-flash")).await);

    let (_, body, _) = sent(&server);
    assert_eq!(
        body["contents"][0]["parts"],
        json!([
            { "inlineData": { "mimeType": "image/png", "data": common::picture_base64() } },
            { "text": "What is this?" },
        ])
    );
}
