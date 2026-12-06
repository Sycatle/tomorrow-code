//! The OpenAI Responses adapter against a local fake server. The streams in `fixtures/openai_*.sse`
//! are real recordings of the Responses API (from the opencode fork's `packages/llm` recordings),
//! except `openai_reasoning_summary.sse`, `openai_stream_error.sse` and the two error bodies, which
//! are written from the documented event and error shapes. Nothing here reaches the network, and
//! the adapter has not been run against the real API.

mod common;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{FAR, Reply, TempDir, TestServer, fixture_text, now_ms, request, write_json};
use futures::StreamExt;
use serde_json::{Value, json};
use tmrw_provider::{
    Account, AccountPlan, AccountRegistry, AuthStore, CacheMode, CacheTtl, Compaction,
    ContentBlock, Effort, ErrorKind, ExplicitCache, ImageSource, Message, Method, MissCause,
    OPENAI, OpenAiConfig, OpenAiProvider, Provider, ProviderError, Request, ResultBlock, Role,
    Secret, SharedMessage, Source, StopReason, StreamEvent, TokenState, ToolContent, ToolSpec,
    Usage, import_account, login_account_api_key_for, logout_account, route,
};

type Events = Vec<Result<StreamEvent, ProviderError>>;

fn config(server: &TestServer, dir: &TempDir) -> OpenAiConfig {
    OpenAiConfig {
        api_base_url: server.url.clone(),
        chatgpt_base_url: server.url.clone(),
        token_url: format!("{}/oauth/token", server.url),
        tmrw_auth: AuthStore::openai(dir.join("tmrw/auth.json")),
        codex_auth_path: dir.join("codex/auth.json"),
        fork_auth_path: dir.join("fork/auth.json"),
        accounts: None,
        cache_retention: None,
        explicit_cache: None,
        holder: None,
    }
}

/// A token shaped like the ChatGPT access token: a JWT whose payload carries `exp` (seconds) and
/// the plan and account of the login. The signature is not checked by anyone.
fn jwt(exp_ms: u64, plan: &str) -> String {
    let part = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
    format!(
        "{}.{}.sig",
        part(json!({"alg": "none"})),
        part(json!({
            "exp": exp_ms / 1000,
            "https://api.openai.com/auth": {
                "chatgpt_plan_type": plan,
                "chatgpt_account_id": "acct-from-claim",
            },
        }))
    )
}

/// Codex's `~/.codex/auth.json`, with fake tokens.
fn write_codex(path: &std::path::Path, access: &str, refresh: &str) {
    write_json(
        path,
        &json!({
            "auth_mode": "chatgpt",
            "OPENAI_API_KEY": null,
            "tokens": {
                "access_token": access,
                "refresh_token": refresh,
                "id_token": "id.token.old",
                "account_id": "acct-1",
            },
            "last_refresh": "2026-01-01T00:00:00Z",
        }),
        0o600,
    );
}

fn write_fork_openai(path: &std::path::Path, access: &str, refresh: &str, expires: u64) {
    write_json(
        path,
        &json!({
            "openai": {
                "type": "oauth",
                "access": access,
                "refresh": refresh,
                "expires": expires,
                "accountId": "acct-fork",
            },
            "anthropic": {"type": "api", "key": "sk-ant-unrelated"},
        }),
        0o600,
    );
}

fn gpt() -> Request {
    Request {
        model: "gpt-5.5".into(),
        ..request()
    }
}

/// A request on a model that has the explicit cache and the update items.
fn explicit() -> Request {
    Request {
        model: "gpt-5.6-terra".into(),
        ..request()
    }
}

fn gpt6() -> Request {
    Request {
        model: "gpt-6-luna".into(),
        ..request()
    }
}

/// `request` with an effort update of the session after its first message.
fn with_update(request: Request, effort: Effort) -> Request {
    let update = tmrw_provider::effort_update(&request.model, effort).expect("a model with it");
    let held = Message {
        role: Role::User,
        content: vec![update],
    };
    let asked = Message {
        role: Role::User,
        content: vec![ContentBlock::text("Weather in Paris?")],
    };
    let messages: Vec<SharedMessage> = vec![asked.into(), held.into()];
    Request {
        messages: messages.into(),
        ..request
    }
}

/// A reply that completes a response with `fields` (usage, input_transformations...) after
/// `items` (output items already written as JSON).
fn completed(items: &[&str], fields: &str) -> Reply {
    let mut stream = String::new();
    for item in items {
        stream.push_str(&format!(
            "event: response.output_item.done\n\
             data: {{\"type\":\"response.output_item.done\",\"item\":{item}}}\n\n"
        ));
    }
    // An event is one line.
    let fields = fields.replace('\n', "");
    stream.push_str(&format!(
        "event: response.completed\n\
         data: {{\"type\":\"response.completed\",\"response\":{{\"output\":[],{fields}}}}}\n\n"
    ));
    Reply::sse(&stream)
}

async fn run(provider: &OpenAiProvider, request: Request) -> Events {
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

fn body(server: &TestServer) -> (Value, std::collections::HashMap<String, String>) {
    let recorded = server.requests().pop().expect("a request");
    (
        serde_json::from_str(&recorded.body).unwrap(),
        recorded.headers,
    )
}

async fn chatgpt_provider(server: &TestServer, dir: &TempDir) -> OpenAiProvider {
    let config = config(server, dir);
    write_codex(&config.codex_auth_path, &jwt(FAR, "plus"), "rt_codex");
    OpenAiProvider::with_config(config)
}

fn tool(name: &str, defer_loading: bool) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: format!("{name} tool"),
        input_schema: json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": {"path": {"type": "string"}},
        }),
        defer_loading,
    }
}

#[tokio::test]
async fn a_text_turn_streams_deltas_and_ends_with_the_message_and_its_usage() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, gpt()).await;

    let deltas: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::TextDelta { text }) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, ["Hello", "!"]);
    let (message, usage, stop) = done(&events);
    // The recorded reasoning item has no encrypted content: it cannot be sent back, so it is not kept.
    assert_eq!(message.content, [ContentBlock::text("Hello!")]);
    assert_eq!((usage.input_tokens, usage.output_tokens), (20, 18));
    assert_eq!(*stop, StopReason::EndTurn);
}

#[tokio::test]
async fn a_function_call_becomes_a_tool_use_with_its_call_id() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_tool_call.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, gpt()).await;

    let (message, usage, stop) = done(&events);
    assert_eq!(
        message.content,
        [ContentBlock::ToolUse {
            id: "call_ZAbAwsIFeJSyPqz3HaHRXBSn".into(),
            name: "get_weather".into(),
            input: json!({"city": "Paris"}),
        }]
    );
    assert_eq!(*stop, StopReason::ToolUse);
    assert_eq!((usage.input_tokens, usage.output_tokens), (61, 18));
}

#[tokio::test]
async fn cached_tokens_are_counted_apart_from_the_input() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_cached.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, gpt()).await;

    let (_, usage, _) = done(&events);
    assert_eq!(usage.input_tokens, 4765 - 4608);
    assert_eq!(usage.cache_read_input_tokens, 4608);
    assert_eq!(usage.output_tokens, 3);
}

#[tokio::test]
async fn reasoning_summaries_stream_and_the_encrypted_state_comes_back_on_the_next_request() {
    let server = TestServer::start(vec![
        Reply::sse(&fixture_text("openai_reasoning_summary.sse")),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, gpt()).await;

    let thinking: String = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::ThinkingDelta { text }) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thinking, "Checking the file\n\nThen edit it");
    let (message, usage, stop) = done(&events);
    assert_eq!(*stop, StopReason::ToolUse);
    assert_eq!(
        (usage.input_tokens, usage.cache_read_input_tokens),
        (56, 64)
    );
    let ContentBlock::Thinking { thinking, .. } = &message.content[0] else {
        panic!("the reasoning is kept first: {:?}", message.content);
    };
    assert_eq!(thinking, "Checking the file\n\nThen edit it");

    let mut next = gpt();
    next.messages.push(message.clone().into());
    next.messages.push(
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call_Fixture0001".into(),
                content: "contents".into(),
                is_error: false,
            }],
        }
        .into(),
    );
    // A reasoning block of Anthropic's has another signature and is never sent to OpenAI.
    let mut messages: Vec<SharedMessage> = next.messages.iter().cloned().collect();
    messages.insert(
        0,
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Thinking {
                thinking: "claude thought".into(),
                signature: "EqQBCkYI".into(),
            }],
        }
        .into(),
    );
    next.messages = messages.into();
    server.requests();
    run(&provider, next).await;

    let (sent, _) = body(&server);
    let input = sent["input"].as_array().unwrap();
    let kinds: Vec<_> = input
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "message",
            "reasoning",
            "function_call",
            "function_call_output"
        ]
    );
    assert_eq!(
        input[1]["encrypted_content"],
        "gAAAAABqFAKEfixtureENCRYPTEDreasoningSTATE_0123456789-_abcdef"
    );
    assert!(input[1].get("id").is_none());
    assert_eq!(input[1]["summary"].as_array().unwrap().len(), 2);
    assert_eq!(input[2]["call_id"], "call_Fixture0001");
    assert_eq!(input[2]["arguments"], r#"{"file_path":"/tmp/a.txt"}"#);
    assert_eq!(input[3]["call_id"], "call_Fixture0001");
    assert_eq!(input[3]["output"], "contents");
}

#[tokio::test]
async fn a_chatgpt_request_is_stateless_and_carries_the_codex_headers() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;
    let access = jwt(FAR, "plus");
    let mut asked = gpt();
    asked.effort = Some(Effort::XHigh);
    asked.cache_key = Some("session-42".into());
    asked.tools = vec![tool("Read", false), tool("Later", true)].into();

    run(&provider, asked).await;

    let recorded = server.requests().pop().unwrap();
    let sent: Value = serde_json::from_str(&recorded.body).unwrap();
    assert_eq!(recorded.path, "/responses");
    assert_eq!(
        recorded.headers["authorization"],
        format!("Bearer {access}")
    );
    assert_eq!(recorded.headers["chatgpt-account-id"], "acct-1");
    assert_eq!(recorded.headers["openai-beta"], "responses=experimental");
    assert_eq!(recorded.headers["originator"], "tmrw");
    assert_eq!(recorded.headers["session_id"], "session-42");
    assert_eq!(recorded.headers["accept"], "text/event-stream");
    assert_eq!(sent["model"], "gpt-5.5");
    assert_eq!(sent["instructions"], "Be brief.");
    assert_eq!(sent["store"], false);
    assert_eq!(sent["stream"], true);
    assert_eq!(sent["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(sent["prompt_cache_key"], "session-42");
    assert_eq!(sent["reasoning"], json!({"effort": "xhigh"}));
    assert!(
        sent.get("max_output_tokens").is_none(),
        "the Codex backend takes none"
    );
    assert_eq!(
        sent["input"][0]["content"][0],
        json!({"type": "input_text", "text": "Weather in Paris?"})
    );
    // OpenAI has no deferred loading: a deferred tool nothing referenced is not sent, and
    // `$schema` is not a parameter.
    let tools = sent["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["type"], "function");
    assert_eq!(tools[0]["name"], "Read");
    assert!(tools[0]["parameters"].get("$schema").is_none());
}

#[tokio::test]
async fn a_deferred_tool_is_sent_once_a_tool_reference_named_it() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;
    let mut asked = gpt();
    asked.tools = vec![tool("Read", false), tool("Later", true)].into();
    asked.messages.push(
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: ToolContent::Blocks(vec![
                    ResultBlock::Text {
                        text: "Later: does things".into(),
                    },
                    ResultBlock::ToolReference {
                        tool_name: "Later".into(),
                    },
                ]),
                is_error: false,
            }],
        }
        .into(),
    );

    run(&provider, asked).await;

    let (sent, _) = body(&server);
    let names: Vec<_> = sent["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Read", "Later"]);
    assert_eq!(sent["input"][1]["output"], "Later: does things\nLater");
}

#[tokio::test]
async fn an_image_a_tool_read_goes_as_a_part_of_the_output() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;
    let mut asked = gpt();
    asked.messages.push(
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: ToolContent::Blocks(vec![
                    ResultBlock::Text {
                        text: "Page 1:".into(),
                    },
                    ResultBlock::Image {
                        source: ImageSource::base64("image/png", b"abc"),
                    },
                ]),
                is_error: false,
            }],
        }
        .into(),
    );

    run(&provider, asked).await;

    let (sent, _) = body(&server);
    assert_eq!(
        sent["input"][1]["output"],
        json!([
            { "type": "input_text", "text": "Page 1:" },
            { "type": "input_image", "image_url": "data:image/png;base64,YWJj" },
        ])
    );
}

#[tokio::test]
async fn an_api_key_goes_to_the_api_with_a_token_budget_and_no_account_header() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let mut config = config(&server, &dir);
    config
        .tmrw_auth
        .save_api_key(&Secret::new("sk-test-key"))
        .unwrap();
    config.cache_retention = Some("24h".into());
    let provider = OpenAiProvider::with_config(config);

    run(&provider, gpt()).await;

    let (sent, headers) = body(&server);
    assert_eq!(headers["authorization"], "Bearer sk-test-key");
    assert!(!headers.contains_key("chatgpt-account-id"));
    assert!(!headers.contains_key("openai-beta"));
    assert_eq!(sent["max_output_tokens"], 1024);
    assert_eq!(sent["prompt_cache_retention"], "24h");
    assert_eq!(sent["store"], false);
}

#[tokio::test]
async fn a_model_that_does_not_reason_gets_no_reasoning_parameters() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;
    let mut asked = gpt();
    asked.model = "gpt-4.1".into();
    asked.effort = Some(Effort::High);

    run(&provider, asked).await;

    let (sent, _) = body(&server);
    assert!(sent.get("reasoning").is_none() && sent.get("include").is_none());
}

fn compacting(compaction: Compaction) -> Request {
    Request {
        compaction,
        ..gpt()
    }
}

fn compaction_stream() -> String {
    let item = r#"{"type":"compaction","id":"cmp_1","encrypted_content":"opaque"}"#;
    format!(
        "event: response.output_item.done\n\
         data: {{\"type\":\"response.output_item.done\",\"item\":{item}}}\n\n\
         event: response.completed\n\
         data: {{\"type\":\"response.completed\",\"response\":{{\"output\":[],\
         \"usage\":{{\"input_tokens\":50,\"output_tokens\":2}}}}}}\n\n"
    )
}

#[tokio::test]
async fn the_threshold_of_a_compaction_goes_to_the_api_as_context_management() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    run(&provider, compacting(Compaction::Threshold(180_000))).await;

    let (sent, _) = body(&server);
    assert_eq!(
        sent["context_management"],
        json!([{"type": "compaction", "compact_threshold": 180_000}])
    );
    assert!(provider.capabilities("gpt-5.5").server_compaction);
}

#[tokio::test]
async fn a_compaction_item_in_the_reply_is_a_block_of_the_message_and_goes_back_as_it_came() {
    let server = TestServer::start(vec![
        Reply::sse(&compaction_stream()),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, compacting(Compaction::Trigger)).await;

    let (message, usage, _) = done(&events);
    assert_eq!(usage.input_tokens, 50);
    assert!(matches!(message.content.as_slice(), [block] if block.is_compaction()));
    let (sent, _) = body(&server);
    assert_eq!(
        sent["input"].as_array().unwrap().last().unwrap(),
        &json!({"type": "compaction_trigger"}),
        "the order ends the input"
    );

    let mut next = gpt();
    next.messages = vec![SharedMessage::new(message)].into();
    run(&provider, next).await;
    let (sent, _) = body(&server);
    assert_eq!(
        sent["input"][0],
        json!({"type": "compaction", "id": "cmp_1", "encrypted_content": "opaque"})
    );
}

#[tokio::test]
async fn a_request_the_api_refuses_for_its_compaction_goes_again_without_it_and_never_carries_it_again()
 {
    let server = TestServer::start(vec![
        Reply::api_error(
            400,
            "invalid_request_error",
            "Unknown parameter: 'context_management'.",
        ),
        Reply::sse(&fixture_text("openai_text.sse")),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let first = run(&provider, compacting(Compaction::Threshold(1_000))).await;
    run(&provider, compacting(Compaction::Threshold(1_000))).await;

    done(&first);
    let sent: Vec<Value> = server
        .requests()
        .iter()
        .map(|recorded| serde_json::from_str(&recorded.body).unwrap())
        .collect();
    assert_eq!(sent.len(), 3);
    assert!(sent[0].get("context_management").is_some());
    assert!(sent[1].get("context_management").is_none());
    assert!(sent[2].get("context_management").is_none());
    assert!(!provider.capabilities("gpt-5.5").server_compaction);
}

#[tokio::test]
async fn an_order_to_compact_the_api_refuses_is_an_error_for_the_session_to_summarize_instead() {
    let server = TestServer::start(vec![Reply::api_error(
        400,
        "invalid_request_error",
        "Unsupported input item type: compaction_trigger.",
    )])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, compacting(Compaction::Trigger)).await;

    assert_eq!(error(&events).kind, ErrorKind::InvalidRequest);
    assert!(
        error(&events)
            .message
            .contains("refused the server compaction")
    );
    assert_eq!(server.requests().len(), 1, "it is not sent again without");
}

#[tokio::test]
async fn the_compact_endpoint_answers_with_the_items_and_what_it_consumed() {
    let server = TestServer::start(vec![Reply::json(
        200,
        r#"{"output":[{"type":"compaction","id":"cmp_1","encrypted_content":"opaque"}],
            "usage":{"input_tokens":120,"output_tokens":5}}"#,
    )])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let compacted = provider.compact(gpt()).await.unwrap();

    assert!(matches!(compacted.blocks.as_slice(), [block] if block.is_compaction()));
    assert_eq!(compacted.usage.input_tokens, 120);
    let recorded = server.requests().pop().unwrap();
    assert!(
        recorded.path.ends_with("/responses/compact"),
        "{}",
        recorded.path
    );
    let sent: Value = serde_json::from_str(&recorded.body).unwrap();
    assert_eq!(sent["model"], "gpt-5.5");
    assert!(sent["input"].is_array());
    for field in [
        "stream",
        "context_management",
        "configuration_update",
        "tools",
    ] {
        assert!(
            sent.get(field).is_none(),
            "{field} was sent to the endpoint"
        );
    }
}

#[tokio::test]
async fn the_compact_endpoint_the_api_does_not_have_is_an_error_to_summarize_after_and_is_not_asked_again()
 {
    let server = TestServer::start(vec![Reply::api_error(
        404,
        "invalid_request_error",
        "Not found.",
    )])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let first = provider.compact(gpt()).await.unwrap_err();
    let second = provider.compact(gpt()).await.unwrap_err();

    assert_eq!(first.kind, ErrorKind::InvalidRequest);
    assert_eq!(second.kind, ErrorKind::InvalidRequest);
    assert_eq!(server.requests().len(), 1);
    assert!(!provider.capabilities("gpt-5.5").server_compaction);
}

#[tokio::test]
async fn the_explicit_cache_marks_the_breakpoint_and_asks_for_the_long_ttl() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let mut config = config(&server, &dir);
    write_codex(&config.codex_auth_path, &jwt(FAR, "plus"), "rt_codex");
    config.explicit_cache = Some(ExplicitCache {
        ttl: CacheTtl::Long,
    });
    let provider = OpenAiProvider::with_config(config);

    run(&provider, explicit()).await;

    let (sent, _) = body(&server);
    assert_eq!(sent["prompt_cache_options"]["mode"], "explicit");
    assert_eq!(sent["prompt_cache_options"]["ttl"], "12h");
    assert!(sent["prompt_cache_options"].get("prewarm").is_none());
    assert!(sent.get("prompt_cache_retention").is_none());
    let last = sent["input"].as_array().unwrap().last().unwrap();
    assert_eq!(
        last["content"].as_array().unwrap().last().unwrap()["prompt_cache_breakpoint"],
        json!({"mode": "explicit"}),
        "{last}"
    );
}

#[tokio::test]
async fn a_model_before_the_explicit_cache_gets_the_retention_and_no_breakpoint() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let mut config = config(&server, &dir);
    config
        .tmrw_auth
        .save_api_key(&Secret::new("sk-test-key"))
        .unwrap();
    config.explicit_cache = Some(ExplicitCache {
        ttl: CacheTtl::Long,
    });
    let provider = OpenAiProvider::with_config(config);

    run(&provider, gpt()).await;

    let (sent, _) = body(&server);
    assert!(sent.get("prompt_cache_options").is_none());
    assert_eq!(sent["prompt_cache_retention"], "24h");
    assert!(!sent.to_string().contains("prompt_cache_breakpoint"));
}

#[tokio::test]
async fn a_prewarm_only_writes_the_cache_and_a_refused_cache_option_goes_again_without() {
    let server = TestServer::start(vec![
        Reply::api_error(
            400,
            "invalid_request_error",
            "Unknown parameter: 'prompt_cache_options'.",
        ),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let mut config = config(&server, &dir);
    write_codex(&config.codex_auth_path, &jwt(FAR, "plus"), "rt_codex");
    config.explicit_cache = Some(ExplicitCache {
        ttl: CacheTtl::Standard,
    });
    let provider = OpenAiProvider::with_config(config);

    run(
        &provider,
        Request {
            prewarm: true,
            ..explicit()
        },
    )
    .await;

    let sent: Vec<Value> = server
        .requests()
        .iter()
        .map(|recorded| serde_json::from_str(&recorded.body).unwrap())
        .collect();
    assert_eq!(sent[0]["prompt_cache_options"]["prewarm"], true);
    assert!(sent[0]["prompt_cache_options"].get("ttl").is_none());
    assert!(sent[1].get("prompt_cache_options").is_none());
    assert!(!sent[1].to_string().contains("prompt_cache_breakpoint"));
    assert!(
        sent[1].get("prompt_cache_retention").is_none(),
        "a model that has the options has no retention to fall back on"
    );
}

#[tokio::test]
async fn the_cache_writes_are_counted_apart_and_by_lifetime() {
    let server = TestServer::start(vec![completed(
        &[],
        r#""usage":{"input_tokens":1000,"output_tokens":7,"input_tokens_details":{
            "cached_tokens":300,"cache_write_tokens":500,
            "cache_write_tokens_details":{"ttl_30m_tokens":200,"ttl_12h_tokens":300}}}"#,
    )])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, explicit()).await;

    let (_, usage, _) = done(&events);
    assert_eq!(usage.input_tokens, 200, "what is neither read nor written");
    assert_eq!(usage.cache_read_input_tokens, 300);
    assert_eq!(usage.cache_creation_input_tokens, 500);
    assert_eq!(usage.cache_creation_1h_input_tokens, 300);
}

#[tokio::test]
async fn what_the_api_removed_from_the_input_is_the_miss_of_the_call() {
    let reasons = [
        ("prefix_mismatch", MissCause::PrefixMismatch),
        ("model_mismatch", MissCause::ModelMismatch),
        ("turn_boundary", MissCause::TurnBoundary),
        ("organization_mismatch", MissCause::AccountSwitched),
        ("end_user_mismatch", MissCause::AccountSwitched),
    ];
    for (reason, cause) in reasons {
        let fields = format!(
            r#""usage":{{"input_tokens":10,"output_tokens":1}},
               "input_transformations":[{{"id":"rs_1","action":"removed","reason":"{reason}"}}]"#
        );
        let server = TestServer::start(vec![completed(&[], &fields)]).await;
        let dir = TempDir::new();
        let provider = chatgpt_provider(&server, &dir).await;

        let events = run(&provider, gpt()).await;

        let miss = events.iter().position(
            |event| matches!(event, Ok(StreamEvent::CacheMiss(miss)) if miss.cause == cause),
        );
        assert_eq!(miss, Some(events.len() - 2), "{reason}: before the message");
        done(&events);
    }
}

#[tokio::test]
async fn the_most_telling_removal_wins_and_none_is_no_miss() {
    let both = r#""input_transformations":[
        {"id":"rs_1","action":"removed","reason":"turn_boundary"},
        {"id":"rs_2","action":"removed","reason":"prefix_mismatch"}]"#;
    let server = TestServer::start(vec![
        completed(&[], both),
        completed(&[], r#""input_transformations":[]"#),
    ])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let first = run(&provider, gpt()).await;
    let second = run(&provider, gpt()).await;

    let misses = |events: &Events| -> Vec<MissCause> {
        events
            .iter()
            .filter_map(|event| match event {
                Ok(StreamEvent::CacheMiss(miss)) => Some(miss.cause),
                _ => None,
            })
            .collect()
    };
    assert_eq!(misses(&first), [MissCause::PrefixMismatch]);
    assert!(misses(&second).is_empty());
}

const UPDATE: &str = r#"{"type":"configuration_update","reasoning":{"effort":"low"}}"#;

#[tokio::test]
async fn a_configuration_update_of_the_server_is_kept_and_goes_back_where_it_was() {
    let server = TestServer::start(vec![
        completed(&[UPDATE], r#""usage":{"input_tokens":1,"output_tokens":1}"#),
        completed(&[], r#""usage":{"input_tokens":1,"output_tokens":1}"#),
        completed(&[], r#""usage":{"input_tokens":1,"output_tokens":1}"#),
    ])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, gpt6()).await;

    let (message, _, _) = done(&events);
    assert!(matches!(message.content.as_slice(), [block] if block.is_configuration_update()));
    let mut next = gpt6();
    next.messages = vec![SharedMessage::new(message)].into();
    run(&provider, next.clone()).await;
    let (sent, _) = body(&server);
    assert_eq!(
        sent["input"][0],
        json!({"type": "configuration_update", "reasoning": {"effort": "low"}})
    );

    next.model = "gpt-5.5".into();
    run(&provider, next).await;
    let (sent, _) = body(&server);
    assert!(
        !sent.to_string().contains("configuration_update"),
        "a model before gpt-6 has no such item"
    );
}

#[tokio::test]
async fn the_effort_changed_in_the_conversation_is_a_block_for_gpt6_and_none_before() {
    let server = TestServer::start(vec![completed(
        &[],
        r#""usage":{"input_tokens":1,"output_tokens":1}"#,
    )])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let block = tmrw_provider::effort_update("gpt-6-luna", Effort::High).expect("a gpt-6 item");
    assert!(block.is_configuration_update());
    assert!(tmrw_provider::effort_update("gpt-5.5", Effort::High).is_none());
    run(&provider, with_update(gpt6(), Effort::High)).await;

    let (sent, _) = body(&server);
    let input = sent["input"].as_array().unwrap();
    assert!(
        input.contains(&json!({"type": "configuration_update", "reasoning": {"effort": "high"}})),
        "{input:?}"
    );
}

#[tokio::test]
async fn the_compact_endpoint_never_sees_the_updates_and_the_window_gets_the_last_back() {
    let server = TestServer::start(vec![Reply::json(
        200,
        r#"{"output":[{"type":"compaction","id":"cmp_1","encrypted_content":"opaque"}],
            "usage":{"input_tokens":120,"output_tokens":5}}"#,
    )])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let compacted = provider
        .compact(with_update(gpt6(), Effort::Low))
        .await
        .unwrap();

    let sent: Value = serde_json::from_str(&server.requests().pop().unwrap().body).unwrap();
    assert!(!sent.to_string().contains("configuration_update"));
    assert!(sent.get("instructions").is_none());
    assert!(compacted.blocks[0].is_compaction());
    assert!(
        compacted
            .blocks
            .last()
            .is_some_and(ContentBlock::is_configuration_update),
        "the settings come back after the window"
    );
}

#[tokio::test]
async fn a_compaction_the_client_asked_for_comes_back_with_the_settings_of_the_conversation() {
    let server = TestServer::start(vec![Reply::sse(&compaction_stream())]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;
    let request = Request {
        compaction: Compaction::Trigger,
        ..with_update(gpt6(), Effort::Low)
    };

    let events = run(&provider, request).await;

    let (message, _, _) = done(&events);
    assert!(message.content[0].is_compaction());
    assert!(message.content[1].is_configuration_update());
}

#[tokio::test]
async fn an_expired_chatgpt_login_is_refreshed_into_the_file_it_came_from() {
    let fresh = jwt(FAR, "plus");
    let token_reply = json!({
        "id_token": "id.token.new",
        "access_token": fresh,
        "refresh_token": "rt_new",
        "expires_in": 3600,
    });
    let server = TestServer::start(vec![
        Reply::json(200, &token_reply.to_string()),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_codex(&config.codex_auth_path, &jwt(1_000_000, "plus"), "rt_old");
    let path = config.codex_auth_path.clone();
    let provider = OpenAiProvider::with_config(config);

    let events = run(&provider, gpt()).await;

    done(&events);
    let recorded = server.requests();
    assert_eq!(recorded[0].path, "/oauth/token");
    assert_eq!(
        recorded[0].headers["content-type"],
        "application/x-www-form-urlencoded"
    );
    assert_eq!(
        recorded[0].body,
        "grant_type=refresh_token&refresh_token=rt_old&client_id=app_EMoamEEZ73f0CkXaXp7hrann"
    );
    assert_eq!(
        recorded[1].headers["authorization"],
        format!("Bearer {fresh}")
    );
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file["tokens"]["access_token"], fresh);
    assert_eq!(file["tokens"]["refresh_token"], "rt_new");
    assert_eq!(file["tokens"]["id_token"], "id.token.new");
    // What the refresh does not own is kept.
    assert_eq!(file["tokens"]["account_id"], "acct-1");
    assert_eq!(file["auth_mode"], "chatgpt");
    assert_ne!(file["last_refresh"], "2026-01-01T00:00:00Z");
    assert!(file["last_refresh"].as_str().unwrap().ends_with('Z'));
    assert_eq!(common::mode(&path), 0o600);
}

#[tokio::test]
async fn a_refresh_the_endpoint_refuses_is_an_auth_error_that_names_no_secret() {
    let server = TestServer::start(vec![Reply::json(
        401,
        r#"{"error":{"code":"refresh_token_reused","message":"echo rt_old"}}"#,
    )])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_codex(&config.codex_auth_path, &jwt(1_000_000, "plus"), "rt_old");
    let provider = OpenAiProvider::with_config(config);

    let events = run(&provider, gpt()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::Auth);
    assert!(failure.message.contains("refresh_token_reused"));
    assert!(!failure.message.contains("rt_old"));
}

#[tokio::test]
async fn the_fork_login_is_the_last_source_and_is_refreshed_in_place() {
    let fresh = jwt(FAR, "plus");
    let token_reply = json!({"access_token": fresh, "expires_in": 3600});
    let server = TestServer::start(vec![
        Reply::json(200, &token_reply.to_string()),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    write_fork_openai(&config.fork_auth_path, "old-access", "rt_fork", 1);
    let path = config.fork_auth_path.clone();
    let provider = OpenAiProvider::with_config(config);

    done(&run(&provider, gpt()).await);

    let (_, headers) = body(&server);
    assert_eq!(headers["chatgpt-account-id"], "acct-fork");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file["openai"]["access"], fresh);
    // No rotation: the refresh token stays.
    assert_eq!(file["openai"]["refresh"], "rt_fork");
    assert!(file["openai"]["expires"].as_u64().unwrap() > now_ms());
    assert_eq!(file["anthropic"]["key"], "sk-ant-unrelated");
}

#[tokio::test]
async fn without_any_login_the_error_says_where_it_looked() {
    let server = TestServer::start(vec![]).await;
    let dir = TempDir::new();
    let provider = OpenAiProvider::with_config(config(&server, &dir));

    let events = run(&provider, gpt()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::Auth);
    assert!(failure.message.contains("~/.codex/auth.json"));
    assert!(server.requests().is_empty());
}

fn codex_account(dir: &TempDir, name: &str, refresh: &str) -> Account {
    let path = dir.join(&format!("{name}/auth.json"));
    write_codex(&path, &jwt(FAR, "plus"), refresh);
    Account {
        provider: OPENAI.into(),
        name: name.into(),
        method: Method::Oauth,
        source: Source::Codex,
        path,
        quota: None,
    }
}

async fn with_accounts(
    server: &TestServer,
    dir: &TempDir,
    accounts: &[Account],
) -> (OpenAiProvider, AccountRegistry) {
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
    config.accounts = AccountPlan::new(accounts.to_vec(), registry.clone());
    (OpenAiProvider::with_config(config), registry)
}

fn usage_limit(headers: bool) -> Reply {
    let reply = Reply::json(429, &fixture_text("openai_usage_limit.json"));
    match headers {
        true => reply.with_headers(&[
            ("x-codex-primary-used-percent", "100.0"),
            ("x-codex-primary-window-minutes", "300"),
            ("x-codex-primary-reset-at", "4102444800"),
            ("x-codex-secondary-used-percent", "37.5"),
            ("x-codex-secondary-window-minutes", "10080"),
            ("x-codex-secondary-reset-at", "4102999999"),
        ]),
        false => reply,
    }
}

#[tokio::test]
async fn a_delegated_chatgpt_login_sends_the_pushed_token_and_its_account() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let path = dir.join("sent/auth.json");
    let delegation = tmrw_provider::Delegation::new(
        OPENAI,
        tmrw_provider::AccessToken {
            access: Secret::new(jwt(FAR, "plus")),
            expires: FAR,
            account_id: Some("acct-desk".into()),
        },
        "poste",
    );
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, delegation.to_bytes()).unwrap();
    let account = Account {
        provider: OPENAI.into(),
        name: "desk".into(),
        method: Method::Oauth,
        source: Source::Tmrw,
        path,
        quota: None,
    };
    let (provider, _) = with_accounts(&server, &dir, &[account]).await;

    let events = run(&provider, gpt()).await;

    done(&events);
    let request = &server.requests()[0];
    assert_eq!(request.headers["chatgpt-account-id"], "acct-desk");
}

#[tokio::test]
async fn an_exhausted_chatgpt_window_moves_the_request_to_the_next_account() {
    let server = TestServer::start(vec![
        usage_limit(true),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let (a, b) = (
        codex_account(&dir, "a", "rt_a"),
        codex_account(&dir, "b", "rt_b"),
    );
    let (provider, registry) = with_accounts(&server, &dir, &[a, b]).await;

    let events = run(&provider, gpt()).await;

    done(&events);
    assert_eq!(server.requests().len(), 2);
    let switches = common::switches(&events);
    assert_eq!(switches.len(), 1);
    assert_eq!(
        (switches[0].from.as_str(), switches[0].to.as_str()),
        ("a", "b")
    );
    assert!(
        switches[0]
            .reason
            .starts_with("five_hour window exhausted, resets in")
    );
    // What the 429 reported is kept for the router.
    let quota = registry
        .load()
        .unwrap()
        .get(OPENAI, "a")
        .unwrap()
        .quota
        .clone()
        .unwrap();
    assert_eq!(quota.status, "rejected");
    assert_eq!(quota.claim.as_deref(), Some("five_hour"));
    assert_eq!(quota.five_hour.unwrap().utilization, 1.0);
    assert_eq!(quota.seven_day.unwrap().utilization, 0.375);
}

#[tokio::test]
async fn the_usage_limit_body_alone_is_enough_to_move_on() {
    let server = TestServer::start(vec![
        usage_limit(false),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let (a, b) = (
        codex_account(&dir, "a", "rt_a"),
        codex_account(&dir, "b", "rt_b"),
    );
    let (provider, _) = with_accounts(&server, &dir, &[a, b]).await;

    let events = run(&provider, gpt()).await;
    done(&events);

    let switches = common::switches(&events);
    assert_eq!(switches.len(), 1);
    assert!(
        switches[0]
            .reason
            .starts_with("unknown window exhausted, resets in")
    );
}

#[tokio::test]
async fn the_request_starts_at_the_account_that_served_last() {
    let server = TestServer::start(vec![
        usage_limit(true),
        Reply::sse(&fixture_text("openai_text.sse")),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let (a, b) = (
        codex_account(&dir, "a", "rt_a"),
        codex_account(&dir, "b", "rt_b"),
    );
    let (provider, _) = with_accounts(&server, &dir, &[a, b]).await;

    run(&provider, gpt()).await;
    run(&provider, gpt()).await;

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[1].headers["authorization"],
        requests[2].headers["authorization"]
    );
}

#[tokio::test]
async fn when_every_account_is_exhausted_the_error_says_so() {
    let server = TestServer::start(vec![usage_limit(true), usage_limit(false)]).await;
    let dir = TempDir::new();
    let (a, b) = (
        codex_account(&dir, "a", "rt_a"),
        codex_account(&dir, "b", "rt_b"),
    );
    let (provider, _) = with_accounts(&server, &dir, &[a, b]).await;

    let events = run(&provider, gpt()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::QuotaExhausted);
    assert!(
        failure
            .message
            .contains("every account of the ChatGPT subscription")
    );
    assert!(failure.message.contains("a: five_hour"));
    assert!(failure.message.contains("b: unknown"));
}

#[tokio::test]
async fn a_transient_429_is_not_an_exhausted_window_and_stays_on_the_account() {
    let server = TestServer::start(vec![
        Reply::json(429, &fixture_text("openai_rate_limit.json")).with_headers(&[
            ("x-codex-primary-used-percent", "41.0"),
            ("x-codex-primary-window-minutes", "300"),
            ("x-codex-primary-reset-at", "4102444800"),
        ]),
        Reply::sse(&fixture_text("openai_text.sse")),
    ])
    .await;
    let dir = TempDir::new();
    let (a, b) = (
        codex_account(&dir, "a", "rt_a"),
        codex_account(&dir, "b", "rt_b"),
    );
    let (provider, _) = with_accounts(&server, &dir, &[a, b]).await;

    let events = run(&provider, gpt()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::RateLimited);
    assert!(
        failure
            .message
            .starts_with("account 'a': HTTP 429: Rate limit reached")
    );
    assert_eq!(server.requests().len(), 1);
    assert!(common::switches(&events).is_empty());
}

#[tokio::test]
async fn without_a_registry_a_usage_limit_is_a_quota_error_and_never_retried() {
    let server = TestServer::start(vec![usage_limit(true), usage_limit(true)]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, gpt()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::QuotaExhausted);
    assert!(failure.message.contains("The usage limit has been reached"));
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn an_api_key_out_of_credit_is_a_quota_error_with_no_failover() {
    let server = TestServer::start(vec![Reply::json(
        429,
        r#"{"error":{"message":"You exceeded your current quota, please check your plan and billing details.","type":"insufficient_quota","param":null,"code":"insufficient_quota"}}"#,
    )])
    .await;
    let dir = TempDir::new();
    let config = config(&server, &dir);
    config
        .tmrw_auth
        .save_api_key(&Secret::new("sk-test-key"))
        .unwrap();
    let provider = OpenAiProvider::with_config(config);

    let events = run(&provider, gpt()).await;

    assert_eq!(error(&events).kind, ErrorKind::QuotaExhausted);
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn http_errors_are_typed() {
    let cases = [
        (
            401,
            r#"{"error":{"code":"invalid_api_key","message":"Incorrect API key"}}"#,
            ErrorKind::Auth,
        ),
        (403, r#"{"detail":"Forbidden"}"#, ErrorKind::Auth),
        (
            400,
            r#"{"error":{"code":"context_length_exceeded","message":"too long"}}"#,
            ErrorKind::InvalidRequest,
        ),
        (
            503,
            r#"{"error":{"code":"server_is_overloaded","message":"busy"}}"#,
            ErrorKind::Overloaded,
        ),
        (
            500,
            r#"{"error":{"type":"server_error","message":"oops"}}"#,
            ErrorKind::Server,
        ),
    ];
    for (status, text, kind) in cases {
        let server = TestServer::start(vec![Reply::json(status, text)]).await;
        let dir = TempDir::new();
        let provider = chatgpt_provider(&server, &dir).await;

        let events = run(&provider, gpt()).await;

        assert_eq!(error(&events).kind, kind, "{status} {text}");
    }
}

#[tokio::test]
async fn an_error_event_in_the_stream_is_typed_like_the_http_one() {
    let server =
        TestServer::start(vec![Reply::sse(&fixture_text("openai_stream_error.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, gpt()).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::RateLimited);
    assert_eq!(failure.message, "Slow down");
}

#[tokio::test]
async fn response_failed_and_incomplete_end_the_turn_as_the_api_says() {
    let created = r#"data: {"type":"response.created","response":{"id":"resp_1","status":"in_progress","output":[]}}"#;
    let failed = r#"data: {"type":"response.failed","response":{"id":"resp_1","status":"failed","error":{"code":"server_error","message":"The model failed"}}}"#;
    let incomplete = r#"data: {"type":"response.incomplete","response":{"id":"resp_1","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[],"usage":{"input_tokens":10,"input_tokens_details":{"cached_tokens":0},"output_tokens":1024,"output_tokens_details":{"reasoning_tokens":1024},"total_tokens":1034}}}"#;
    let server = TestServer::start(vec![
        Reply::sse(&format!("{created}\n\n{failed}\n\n")),
        Reply::sse(&format!("{created}\n\n{incomplete}\n\n")),
    ])
    .await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let first = run(&provider, gpt()).await;
    let second = run(&provider, gpt()).await;

    assert_eq!(error(&first).kind, ErrorKind::Server);
    assert_eq!(*done(&second).2, StopReason::MaxTokens);
    assert_eq!(done(&second).1.output_tokens, 1024);
}

#[tokio::test]
async fn a_stream_cut_before_completion_is_a_network_error() {
    let text = fixture_text("openai_text.sse");
    let cut = text.split("event: response.completed").next().unwrap();
    let server = TestServer::start(vec![Reply::sse(cut)]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    let events = run(&provider, gpt()).await;

    assert_eq!(error(&events).kind, ErrorKind::Network);
}

#[test]
fn capabilities_are_declared_by_model() {
    let provider = OpenAiProvider::with_config(OpenAiConfig::default());

    let gpt5 = provider.capabilities("gpt-5.5");
    assert_eq!(gpt5.cache, CacheMode::Keyed);
    assert!(gpt5.effort && gpt5.thinking);
    assert!(!gpt5.deferred_tools && gpt5.server_tools);
    assert!(!provider.capabilities("gpt-4.1-nano").server_tools);
    assert_eq!(gpt5.max_context, 272_000);
    let gpt41 = provider.capabilities("gpt-4.1");
    assert!(!gpt41.effort && !gpt41.thinking);
    assert_eq!(gpt41.max_context, 1_047_576);
}

#[test]
fn a_model_is_routed_to_the_provider_that_names_it() {
    for model in [
        "gpt-5.5",
        "gpt-4.1",
        "codex-mini-latest",
        "o3",
        "o4-mini",
        "chatgpt-4o-latest",
    ] {
        assert_eq!(route(model), OPENAI, "{model}");
    }
    for model in ["claude-sonnet-4-5", "opus", "some-local-model"] {
        assert_eq!(route(model), "anthropic", "{model}");
    }
}

#[tokio::test]
async fn a_codex_login_is_imported_as_an_account_and_its_origin_is_left_alone() {
    let dir = TempDir::new();
    let path = dir.join("codex/auth.json");
    write_codex(&path, &jwt(FAR, "plus"), "rt_codex");
    let before = std::fs::read(&path).unwrap();
    let registry = AccountRegistry::new(dir.join("config/accounts.json"));

    let imported = import_account(&registry, OPENAI, Source::Codex, &path, "chatgpt")
        .await
        .unwrap();

    assert!(imported.added);
    assert_eq!(imported.account.provider, OPENAI);
    assert_eq!(
        imported.account.subscription().as_deref(),
        Some("chatgpt (plus)")
    );
    assert!(matches!(
        imported.account.token_state(),
        TokenState::Valid(_)
    ));
    let again = import_account(&registry, OPENAI, Source::Codex, &path, "chatgpt")
        .await
        .unwrap();
    assert!(!again.added);
    logout_account(&registry, OPENAI, "chatgpt").await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(registry.load().unwrap().of(OPENAI).is_empty());
}

#[tokio::test]
async fn the_fork_openai_entry_is_imported_but_an_api_key_in_a_foreign_store_is_not() {
    let dir = TempDir::new();
    let registry = AccountRegistry::new(dir.join("config/accounts.json"));
    let oauth = dir.join("fork/auth.json");
    write_fork_openai(&oauth, &jwt(1_000_000, "pro"), "rt_fork", 1);
    let key = dir.join("other/auth.json");
    write_json(
        &key,
        &json!({"openai": {"type": "api", "key": "sk-foreign"}}),
        0o600,
    );

    let imported = import_account(&registry, OPENAI, Source::Fork, &oauth, "fork")
        .await
        .unwrap();
    let refused = import_account(&registry, OPENAI, Source::Fork, &key, "keyed").await;

    assert_eq!(
        imported.account.subscription().as_deref(),
        Some("chatgpt (pro)")
    );
    assert!(matches!(
        imported.account.token_state(),
        TokenState::Expired(1)
    ));
    assert!(
        refused
            .unwrap_err()
            .message
            .contains("no ChatGPT subscription login")
    );
    assert_eq!(registry.load().unwrap().of(OPENAI).len(), 1);
}

#[tokio::test]
async fn an_api_key_account_lives_in_tmrws_own_openai_file() {
    let dir = TempDir::new();
    let registry = AccountRegistry::new(dir.join("config/accounts.json"));
    let accounts = dir.join("accounts");

    let account = login_account_api_key_for(&registry, OPENAI, &accounts, "billing", || {
        Ok("sk-test-key\n".into())
    })
    .await
    .unwrap();

    assert_eq!(account.path, accounts.join("openai/billing.json"));
    assert_eq!(account.method, Method::ApiKey);
    assert_eq!(account.token_state(), TokenState::ApiKey);
    assert_eq!(common::mode(&account.path), 0o600);
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(&account.path).unwrap()).unwrap();
    assert_eq!(stored["openai"]["type"], "api");
    assert!(
        logout_account(&registry, OPENAI, "billing")
            .await
            .unwrap()
            .tokens_removed
    );
    assert!(!account.path.exists());
}

#[tokio::test]
async fn a_pasted_image_goes_out_as_an_input_image_with_a_data_url() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text("openai_text.sse"))]).await;
    let dir = TempDir::new();
    let provider = chatgpt_provider(&server, &dir).await;

    done(&run(&provider, common::pasted("gpt-5.5")).await);

    let (body, _) = body(&server);
    let message = body["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["role"] == "user")
        .expect("the user message");
    assert_eq!(
        message["content"],
        json!([
            {
                "type": "input_image",
                "image_url": format!("data:image/png;base64,{}", common::picture_base64()),
            },
            { "type": "input_text", "text": "What is this?" },
        ])
    );
}

#[tokio::test]
async fn only_the_models_that_see_are_said_to_read_images() {
    let provider =
        OpenAiProvider::with_config(config(&TestServer::start(vec![]).await, &TempDir::new()));

    for model in ["gpt-5.5", "gpt-4o-mini", "o3", "gpt-5-codex"] {
        assert!(provider.capabilities(model).images, "{model}");
    }
    for model in ["o3-mini", "o1-mini", "gpt-3.5-turbo", "text-embedding-3"] {
        assert!(!provider.capabilities(model).images, "{model}");
    }
}
