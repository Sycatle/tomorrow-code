//! The OpenAI-compatible Chat Completions adapter against a local fake server.
//! `fixtures/compat_*.sse` are real recordings (OpenRouter, DeepSeek, Groq, from the opencode fork's
//! `packages/llm` recordings). Everything else is written by hand from the documented shapes: the
//! Ollama streams (a tool call whole in one chunk, `reasoning` deltas, calls that all have index 0),
//! the `/api/show` answer, the broken tool-call arguments, and the error bodies. Nothing here
//! reaches the network, and the adapter has not been run against any real server.

mod common;

use common::{Reply, TestServer, fixture_text, request};
use futures::StreamExt;
use serde_json::{Value, json};
use std::collections::HashMap;
use tmrw_provider::{
    COMPAT, CacheMode, CompatConfig, CompatProvider, ContentBlock, Endpoint, ErrorKind, Message,
    Probed, Provider, ProviderError, Request, Role, StopReason, StreamEvent, ToolContent, ToolSpec,
    Usage, endpoints,
};

type Events = Vec<Result<StreamEvent, ProviderError>>;

fn endpoint(name: &str, server: &TestServer) -> Endpoint {
    Endpoint {
        name: name.into(),
        base_url: format!("{}/v1", server.url),
        ..Endpoint::default()
    }
}

fn provider(endpoints: Vec<Endpoint>, env: &[(&str, &str)]) -> CompatProvider {
    CompatProvider::with_config(CompatConfig {
        endpoints,
        env: env
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect::<HashMap<_, _>>(),
    })
}

fn ask(model: &str) -> Request {
    Request {
        model: model.into(),
        tools: vec![weather_tool()].into(),
        ..request()
    }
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
        }),
        defer_loading: false,
    }
}

async fn run(provider: &CompatProvider, request: Request) -> Events {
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

fn sent(server: &TestServer) -> (String, Value, HashMap<String, String>) {
    let recorded = server.requests().pop().expect("a request");
    (
        recorded.path,
        serde_json::from_str(&recorded.body).unwrap(),
        recorded.headers,
    )
}

/// Chunks as a server frames them, closed by `[DONE]`.
fn stream(chunks: &[Value]) -> Reply {
    let mut body: String = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect();
    body.push_str("data: [DONE]\n\n");
    Reply::sse(&body)
}

fn chunk(delta: Value, finish: Option<&str>) -> Value {
    json!({
        "id": "chatcmpl-1",
        "object": "chat.completion.chunk",
        "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
    })
}

fn tool_call_chunk(calls: Value, finish: Option<&str>) -> Value {
    chunk(
        json!({ "role": "assistant", "content": "", "tool_calls": calls }),
        finish,
    )
}

/// What an Ollama model that wrote broken arguments streams, whole in one chunk.
async fn arguments_of(arguments: &str) -> Value {
    let server = TestServer::start(vec![stream(&[
        tool_call_chunk(
            json!([{ "id": "call_1", "index": 0, "type": "function",
                "function": { "name": "get_weather", "arguments": arguments } }]),
            None,
        ),
        chunk(json!({}), Some("tool_calls")),
    ])])
    .await;
    let provider = provider(vec![endpoint("ollama", &server)], &[]);
    let events = run(&provider, ask("ollama/qwen2.5-coder:7b")).await;
    match &done(&events).0.content[..] {
        [ContentBlock::ToolUse { input, .. }] => input.clone(),
        other => panic!("unexpected content: {other:?}"),
    }
}

#[tokio::test]
async fn a_text_turn_goes_to_the_named_endpoint_with_its_key_and_the_model_without_the_prefix() {
    let server = TestServer::start(vec![Reply::sse(&fixture_text(
        "compat_openrouter_text.sse",
    ))])
    .await;
    // The preset names the key variable; the test points its URL at the fake server.
    let mut stand_in = endpoints(&serde_json::Map::new())
        .unwrap()
        .into_iter()
        .find(|endpoint| endpoint.name == "openrouter")
        .unwrap();
    assert_eq!(stand_in.api_key_env.as_deref(), Some("OPENROUTER_API_KEY"));
    assert!(stand_in.cache);
    stand_in.base_url = format!("{}/v1", server.url);
    let provider = provider(vec![stand_in], &[("OPENROUTER_API_KEY", "sk-or-test")]);

    let events = run(&provider, ask("openrouter/openai/gpt-4o-mini")).await;

    let deltas: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Ok(StreamEvent::TextDelta { text }) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, ["Hello", "!"]);
    let (message, usage, stop) = done(&events);
    assert_eq!(
        message.content,
        [ContentBlock::Text {
            text: "Hello!".into()
        }]
    );
    assert_eq!((usage.input_tokens, usage.output_tokens), (21, 3));
    assert_eq!(*stop, StopReason::EndTurn);

    let (path, body, headers) = sent(&server);
    assert_eq!(path, "/v1/chat/completions");
    assert_eq!(headers["authorization"], "Bearer sk-or-test");
    assert_eq!(body["model"], "openai/gpt-4o-mini");
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"], json!({ "include_usage": true }));
    assert_eq!(body["max_tokens"], 1024);
    assert_eq!(
        body["messages"][0],
        json!({ "role": "system", "content": "Be brief." })
    );
    assert_eq!(
        body["messages"][1],
        json!({ "role": "user", "content": "Weather in Paris?" })
    );
    assert_eq!(
        body["tools"][0],
        json!({ "type": "function", "function": {
            "name": "get_weather",
            "description": "Weather of a city",
            "parameters": {
                "type": "object",
                "properties": { "city": { "type": "string" } },
                "required": ["city"],
            },
        } })
    );
}

#[tokio::test]
async fn tool_call_fragments_are_assembled_by_index_whatever_the_server() {
    let server = TestServer::start(vec![
        Reply::sse(&fixture_text("compat_openrouter_tool_call.sse")),
        Reply::sse(&fixture_text("compat_groq_tool_call.sse")),
    ])
    .await;
    let provider = provider(vec![endpoint("srv", &server)], &[]);

    for (expected_id, usage) in [
        ("call_L7mHMq49ZSUTBHjLJfBIP2eT", None),
        ("mcf2d8nn1", Some((249, 10))),
    ] {
        let events = run(&provider, ask("srv/some-model")).await;
        let (message, got, stop) = done(&events);
        assert_eq!(
            message.content,
            [ContentBlock::ToolUse {
                id: expected_id.into(),
                name: "get_weather".into(),
                input: json!({ "city": "Paris" }),
            }]
        );
        assert_eq!(*stop, StopReason::ToolUse);
        if let Some((input, output)) = usage {
            // Groq reports the usage in a chunk of its own, after the finish.
            assert_eq!((got.input_tokens, got.output_tokens), (input, output));
        }
    }
}

#[tokio::test]
async fn deepseek_cache_hits_are_counted_apart() {
    let server = TestServer::start(vec![
        Reply::sse(&fixture_text("compat_deepseek_text.sse")),
        stream(&[json!({
            "choices": [{ "index": 0, "delta": { "content": "x" }, "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 1000, "completion_tokens": 5,
                "prompt_cache_hit_tokens": 900, "prompt_cache_miss_tokens": 100 },
        })]),
    ])
    .await;
    let provider = provider(vec![endpoint("deepseek", &server)], &[]);

    let events = run(&provider, ask("deepseek/deepseek-chat")).await;
    assert_eq!(done(&events).1.output_tokens, 2);
    let events = run(&provider, ask("deepseek/deepseek-chat")).await;
    let usage = done(&events).1;
    assert_eq!(
        (
            usage.input_tokens,
            usage.cache_read_input_tokens,
            usage.output_tokens
        ),
        (100, 900, 5)
    );
}

#[tokio::test]
async fn an_ollama_stream_with_reasoning_and_calls_that_all_have_index_zero() {
    let server = TestServer::start(vec![stream(&[
        chunk(
            json!({ "role": "assistant", "content": "", "reasoning": "I should look." }),
            None,
        ),
        chunk(json!({ "content": "Checking " }), None),
        chunk(json!({ "content": "both." }), None),
        tool_call_chunk(
            json!([{ "id": "call_aaa", "index": 0, "type": "function",
                "function": { "name": "get_weather", "arguments": "{\"city\":\"Paris\"}" } }]),
            None,
        ),
        tool_call_chunk(
            json!([{ "id": "call_bbb", "index": 0, "type": "function",
                "function": { "name": "get_weather", "arguments": "{\"city\":\"Rome\"}" } }]),
            None,
        ),
        chunk(json!({}), Some("tool_calls")),
        json!({ "choices": [], "usage": { "prompt_tokens": 120, "completion_tokens": 30 } }),
    ])])
    .await;
    let provider = provider(vec![endpoint("ollama", &server)], &[]);

    let events = run(&provider, ask("ollama/qwen3:8b")).await;

    assert!(events.iter().any(|event| matches!(
        event,
        Ok(StreamEvent::ThinkingDelta { text }) if text == "I should look."
    )));
    let (message, usage, stop) = done(&events);
    assert_eq!(
        message.content,
        [
            ContentBlock::Text {
                text: "Checking both.".into()
            },
            ContentBlock::ToolUse {
                id: "call_aaa".into(),
                name: "get_weather".into(),
                input: json!({ "city": "Paris" }),
            },
            ContentBlock::ToolUse {
                id: "call_bbb".into(),
                name: "get_weather".into(),
                input: json!({ "city": "Rome" }),
            },
        ]
    );
    assert_eq!((usage.input_tokens, usage.output_tokens), (120, 30));
    assert_eq!(*stop, StopReason::ToolUse);
    // No key for a local endpoint.
    assert!(!sent(&server).2.contains_key("authorization"));
}

#[tokio::test]
async fn broken_tool_call_arguments_are_repaired() {
    assert_eq!(
        arguments_of("```json\n{\"city\": \"Paris\"}\n```").await,
        json!({ "city": "Paris" })
    );
    assert_eq!(
        arguments_of("{'city': 'Paris',}").await,
        json!({ "city": "Paris" })
    );
    assert_eq!(
        arguments_of("\"{\\\"city\\\":\\\"Paris\\\"}\"").await,
        json!({ "city": "Paris" })
    );
    assert_eq!(
        arguments_of("{\"city\": \"Par").await,
        json!({ "city": "Par" })
    );
    assert_eq!(arguments_of("").await, json!({}));
    // What cannot be read becomes an empty input, which the tool then rejects.
    assert_eq!(
        arguments_of("I will check the weather in Paris").await,
        json!({})
    );
}

#[tokio::test]
async fn the_history_goes_out_as_chat_messages_with_tool_results_as_tool_messages() {
    let server =
        TestServer::start(vec![Reply::sse(&fixture_text("compat_deepseek_text.sse"))]).await;
    let provider = provider(vec![endpoint("ollama", &server)], &[]);
    let mut asked = ask("ollama/qwen3:8b");
    asked.messages = vec![
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "Weather?".into(),
            }],
        }
        .into(),
        Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    thinking: "hmm".into(),
                    signature: "sig".into(),
                },
                ContentBlock::Text {
                    text: "Let me see.".into(),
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
            content: vec![
                ContentBlock::ToolResult {
                    tool_use_id: "toolu_1".into(),
                    content: ToolContent::Text("18 C".into()),
                    is_error: false,
                },
                ContentBlock::Text {
                    text: "And tomorrow?".into(),
                },
            ],
        }
        .into(),
    ]
    .into();

    done(&run(&provider, asked).await);

    let (_, body, _) = sent(&server);
    assert_eq!(
        body["messages"],
        json!([
            { "role": "system", "content": "Be brief." },
            { "role": "user", "content": "Weather?" },
            { "role": "assistant", "content": "Let me see.", "tool_calls": [{
                "id": "toolu_1", "type": "function",
                "function": { "name": "get_weather", "arguments": "{\"city\":\"Paris\"}" },
            }] },
            { "role": "tool", "tool_call_id": "toolu_1", "content": "18 C" },
            { "role": "user", "content": "And tomorrow?" },
        ])
    );
}

#[tokio::test]
async fn mistral_gets_tool_call_ids_of_nine_characters_the_same_on_both_sides() {
    let server =
        TestServer::start(vec![Reply::sse(&fixture_text("compat_deepseek_text.sse"))]).await;
    let mut mistral = endpoint("mistral", &server);
    mistral.short_tool_ids = true;
    let provider = provider(vec![mistral], &[]);
    let mut asked = ask("mistral/mistral-large-2411");
    asked.messages = vec![
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "toolu_01ABCdefGHI".into(),
                name: "get_weather".into(),
                input: json!({}),
            }],
        }
        .into(),
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "toolu_01ABCdefGHI".into(),
                content: ToolContent::Text("ok".into()),
                is_error: false,
            }],
        }
        .into(),
    ]
    .into();

    done(&run(&provider, asked).await);

    let (_, body, _) = sent(&server);
    let call = body["messages"][1]["tool_calls"][0]["id"].as_str().unwrap();
    assert_eq!(call.len(), 9);
    assert!(call.chars().all(|ch| ch.is_ascii_alphanumeric()));
    assert_eq!(body["messages"][2]["tool_call_id"], call);
}

#[tokio::test]
async fn http_errors_are_typed_and_name_the_endpoint() {
    let ollama = |status, body: &str| Reply::json(status, body);
    let server = TestServer::start(vec![
        Reply::json(401, r#"{"error":{"message":"Invalid API key","code":"invalid_api_key"}}"#),
        Reply::json(402, r#"{"error":{"message":"Insufficient credits","code":402}}"#),
        Reply::json(429, r#"{"error":{"message":"slow down","type":"rate_limit_error"}}"#),
        Reply::json(
            429,
            r#"{"error":{"message":"You exceeded your current quota","type":"insufficient_quota"}}"#,
        ),
        Reply::json(503, r#"{"message":"Service unavailable","type":"service_unavailable"}"#),
        ollama(404, r#"{"error":{"message":"model \"qwen9\" not found, try pulling it first","type":"api_error"}}"#),
        Reply::json(400, r#"{"error":"bad request as a plain string"}"#),
        Reply::json(500, "<html>boom</html>"),
    ])
    .await;
    let mut ollama = endpoint("ollama", &server);
    ollama.ollama = true;
    let provider = provider(vec![ollama], &[]);

    let mut seen = Vec::new();
    for _ in 0..8 {
        let events = run(&provider, ask("ollama/qwen9")).await;
        seen.push(error(&events).clone());
    }

    let kinds: Vec<_> = seen.iter().map(|error| error.kind).collect();
    assert_eq!(
        kinds,
        [
            ErrorKind::Auth,
            ErrorKind::QuotaExhausted,
            ErrorKind::RateLimited,
            ErrorKind::QuotaExhausted,
            ErrorKind::Overloaded,
            ErrorKind::InvalidRequest,
            ErrorKind::InvalidRequest,
            ErrorKind::Server,
        ]
    );
    assert!(
        seen.iter()
            .all(|error| error.message.starts_with("endpoint 'ollama': HTTP "))
    );
    assert!(seen[5].message.contains("ollama pull qwen9"));
    assert!(seen[6].message.contains("plain string"));
    assert!(seen[7].message.contains("boom"));
}

#[tokio::test]
async fn an_error_chunk_in_the_stream_is_typed_and_a_cut_stream_is_a_network_error() {
    let server = TestServer::start(vec![
        stream(&[
            json!({ "error": { "message": "upstream overloaded", "code": "overloaded_error" } }),
        ]),
        Reply::sse(&format!(
            "data: {}\n\n",
            chunk(json!({ "content": "half" }), None)
        )),
        Reply::sse(""),
    ])
    .await;
    let provider = provider(vec![endpoint("srv", &server)], &[]);

    let events = run(&provider, ask("srv/m")).await;
    assert_eq!(error(&events).kind, ErrorKind::Overloaded);
    let events = run(&provider, ask("srv/m")).await;
    assert!(matches!(events[0], Ok(StreamEvent::TextDelta { .. })));
    assert_eq!(error(&events).kind, ErrorKind::Network);
    let events = run(&provider, ask("srv/m")).await;
    assert_eq!(error(&events).kind, ErrorKind::Network);
}

#[tokio::test]
async fn a_body_that_ends_after_the_finish_reason_is_enough_without_done() {
    let server = TestServer::start(vec![Reply::sse(&format!(
        "data: {}\n\ndata: {}\n\n",
        chunk(json!({ "content": "ok" }), None),
        chunk(json!({}), Some("length")),
    ))])
    .await;
    let provider = provider(vec![endpoint("srv", &server)], &[]);

    let events = run(&provider, ask("srv/m")).await;

    assert_eq!(*done(&events).2, StopReason::MaxTokens);
}

#[tokio::test]
async fn a_request_that_cannot_be_served_fails_before_the_network() {
    let server = TestServer::start(vec![]).await;
    let mut hosted = endpoint("hosted", &server);
    hosted.api_key_env = Some("HOSTED_KEY".into());
    let mut listed = endpoint("listed", &server);
    listed.models = vec!["a".into(), "b".into()];
    let provider = provider(vec![hosted, listed], &[]);

    let cases = [
        ("hosted/m", ErrorKind::Auth, "set HOSTED_KEY"),
        (
            "nowhere/m",
            ErrorKind::InvalidRequest,
            "unknown endpoint 'nowhere'",
        ),
        ("listed/c", ErrorKind::InvalidRequest, "lists: a, b"),
        (
            "plain-model",
            ErrorKind::InvalidRequest,
            "does not name an endpoint",
        ),
    ];
    for (model, kind, message) in cases {
        let events = run(&provider, ask(model)).await;
        assert_eq!(error(&events).kind, kind, "{model}");
        assert!(
            error(&events).message.contains(message),
            "{model}: {}",
            error(&events).message
        );
    }
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn an_unreachable_local_server_is_reported_as_not_running() {
    // A port nothing listens on.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let provider = provider(
        vec![Endpoint {
            name: "ollama".into(),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            local: true,
            ..Endpoint::default()
        }],
        &[],
    );

    let events = run(&provider, ask("ollama/qwen3")).await;

    let failure = error(&events);
    assert_eq!(failure.kind, ErrorKind::Network);
    assert!(failure.message.contains("cannot reach endpoint 'ollama'"));
    assert!(failure.message.contains("is the server running?"));
}

#[tokio::test]
async fn the_context_window_of_an_ollama_model_comes_from_api_show() {
    let server = TestServer::start(vec![
        Reply::json(
            200,
            &json!({
                "modelfile": "FROM qwen2.5-coder:7b",
                "parameters": "stop \"<|im_end|>\"",
                "model_info": {
                    "general.architecture": "qwen2",
                    "qwen2.context_length": 32768,
                    "qwen2.embedding_length": 3584,
                },
                "capabilities": ["completion", "tools", "insert"],
            })
            .to_string(),
        ),
        Reply::json(404, r#"{"error":"model 'ghost' not found"}"#),
    ])
    .await;
    let mut ollama = endpoint("ollama", &server);
    ollama.local = true;
    ollama.ollama = true;
    let provider = provider(vec![ollama, endpoint("srv", &server)], &[]);

    // Before the probe: the small default of a local server.
    assert_eq!(
        provider.capabilities("ollama/qwen2.5-coder:7b").max_context,
        8_192
    );

    let probed = provider.probe("ollama/qwen2.5-coder:7b").await;

    assert_eq!(
        probed,
        Some(Probed {
            context: Some(32_768),
            num_ctx_set: false,
            tools: Some(true),
            vision: Some(false),
        })
    );
    let recorded = server.requests().pop().unwrap();
    // The origin of the server, not its /v1 API.
    assert_eq!(recorded.path, "/api/show");
    assert_eq!(
        serde_json::from_str::<Value>(&recorded.body).unwrap(),
        json!({ "model": "qwen2.5-coder:7b" })
    );
    assert_eq!(
        provider.capabilities("ollama/qwen2.5-coder:7b").max_context,
        32_768
    );
    assert_eq!(provider.probe("ollama/ghost").await, None);
    // Not an Ollama endpoint: nothing to ask.
    assert_eq!(provider.probe("srv/m").await, None);
    assert!(server.requests().len() == 1);
}

#[test]
fn capabilities_assume_nothing_a_server_did_not_declare() {
    let mut deepseek = Endpoint {
        name: "deepseek".into(),
        base_url: "https://x/v1".into(),
        cache: true,
        ..Endpoint::default()
    };
    let local = Endpoint {
        name: "lmstudio".into(),
        base_url: "http://x/v1".into(),
        local: true,
        ..Endpoint::default()
    };
    let plain = Endpoint {
        name: "plain".into(),
        base_url: "https://y/v1".into(),
        ..Endpoint::default()
    };
    deepseek.models = vec![];
    let provider = provider(vec![deepseek, local, plain], &[]);

    let hosted = provider.capabilities("deepseek/deepseek-chat");
    assert_eq!(hosted.cache, CacheMode::Automatic);
    assert_eq!(hosted.max_context, 128_000);
    assert!(!hosted.effort && !hosted.thinking && !hosted.images);
    assert!(!hosted.deferred_tools && !hosted.server_tools);
    let local = provider.capabilities("lmstudio/qwen");
    assert_eq!(local.cache, CacheMode::None);
    assert_eq!(local.max_context, 8_192);
    assert_eq!(provider.capabilities("plain/x").cache, CacheMode::None);
    // An endpoint nobody configured: the most prudent answer.
    assert_eq!(provider.capabilities("ghost/x").cache, CacheMode::None);
    assert_eq!(COMPAT, "compat");
}

#[tokio::test]
async fn a_pasted_image_goes_out_as_typed_parts_and_a_plain_message_stays_a_string() {
    let server =
        TestServer::start(vec![Reply::sse(&fixture_text("compat_deepseek_text.sse"))]).await;
    let provider = provider(vec![endpoint("ollama", &server)], &[]);
    let mut asked = common::pasted("ollama/llava");
    asked.messages.push(
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "Again?".into(),
            }],
        }
        .into(),
    );

    done(&run(&provider, asked).await);

    let (_, body, _) = sent(&server);
    assert_eq!(
        body["messages"],
        json!([
            { "role": "system", "content": "Be brief." },
            { "role": "user", "content": [
                {
                    "type": "image_url",
                    "image_url": {
                        "url": format!("data:image/png;base64,{}", common::picture_base64()),
                    },
                },
                { "type": "text", "text": "What is this?" },
            ] },
            { "role": "user", "content": "Again?" },
        ])
    );
}

#[test]
fn an_endpoint_reads_images_only_when_its_configuration_says_so() {
    let sees = Endpoint {
        name: "vision".into(),
        base_url: "http://localhost:1/v1".into(),
        images: true,
        ..Endpoint::default()
    };
    let blind = Endpoint {
        name: "text".into(),
        base_url: "http://localhost:1/v1".into(),
        ..Endpoint::default()
    };
    let provider = provider(vec![sees, blind], &[]);

    assert!(provider.capabilities("vision/llava").images);
    assert!(!provider.capabilities("text/qwen3").images);
    assert!(!provider.capabilities("ghost/x").images);
}

#[tokio::test]
async fn an_ollama_model_reads_images_when_api_show_lists_vision() {
    let show = |capabilities: Value| {
        Reply::json(200, &json!({ "capabilities": capabilities }).to_string())
    };
    let server = TestServer::start(vec![
        show(json!(["completion", "vision"])),
        show(json!(["completion", "tools"])),
    ])
    .await;
    let mut ollama = endpoint("ollama", &server);
    ollama.local = true;
    ollama.ollama = true;
    let provider = provider(vec![ollama], &[]);

    assert!(!provider.capabilities("ollama/llava").images);
    provider.probe("ollama/llava").await;
    provider.probe("ollama/qwen3").await;

    assert!(provider.capabilities("ollama/llava").images);
    assert!(!provider.capabilities("ollama/qwen3").images);
}
