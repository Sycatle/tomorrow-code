//! OpenAI-compatible Chat Completions client for named endpoints: OpenRouter, Mistral, DeepSeek,
//! Ollama, LM Studio, or any server that speaks `/chat/completions` (ADR 0016).
//!
//! A model is named `endpoint/model`; the endpoint is found by name among the presets and the
//! `endpoints` of `tmrw.jsonc`. Choosing an endpoint is the explicit opt-in to its billing, so
//! the key is read from the environment variable the endpoint names (`api_key_env`), and from
//! nowhere else. A local endpoint has no key.

mod repair;
mod sse;

use crate::anthropic::network_error;
use crate::shared::{
    self, Body, Canonical, Fragment, Plain, Referenced, ToolFormat, Top, WireFormat, joined,
};
use crate::{
    CacheMode, Capabilities, ContentBlock, ErrorKind, Message, Provider, ProviderError, Request,
    Role, StreamEvent, ToolSpec, split_endpoint,
};
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sse::Decoder;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// A server that speaks Chat Completions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Endpoint {
    /// The name that prefixes the model: `ollama` in `ollama/qwen3`.
    #[serde(skip)]
    pub name: String,
    /// `{base_url}/chat/completions` is the URL of the request.
    pub base_url: String,
    /// The environment variable that holds the key. None: the server takes no key.
    pub api_key_env: Option<String>,
    /// The models the endpoint serves. Empty: any name is sent as it is.
    pub models: Vec<String>,
    /// A server on this machine: no cost, a small default context, and a profile for small models.
    pub local: bool,
    /// An Ollama server: `/api/show` tells the context window of a model.
    pub ollama: bool,
    /// An LM Studio server: its REST API tells the context a model is loaded with.
    pub lmstudio: bool,
    /// The server caches the prompt prefix by itself and says so in its usage.
    pub cache: bool,
    /// The server wants tool call ids of nine letters and digits (Mistral).
    pub short_tool_ids: bool,
    /// The models of the endpoint read images (`image_url` parts). Off unless the configuration
    /// says so, or, on an Ollama endpoint, `/api/show` lists `vision` for the model: nothing is
    /// assumed of a model nobody has described.
    pub images: bool,
}

/// The endpoints a user does not have to configure.
fn presets() -> Vec<Endpoint> {
    let hosted = |name: &str, base_url: &str, key: &str| Endpoint {
        name: name.into(),
        base_url: base_url.into(),
        api_key_env: Some(key.into()),
        ..Endpoint::default()
    };
    vec![
        Endpoint {
            cache: true,
            ..hosted(
                "openrouter",
                "https://openrouter.ai/api/v1",
                "OPENROUTER_API_KEY",
            )
        },
        Endpoint {
            short_tool_ids: true,
            ..hosted("mistral", "https://api.mistral.ai/v1", "MISTRAL_API_KEY")
        },
        Endpoint {
            cache: true,
            // The base URL the pricing page documents (OpenAI format, seen 2026-11-29); the
            // request goes to `https://api.deepseek.com/chat/completions`, as in the API guide.
            ..hosted("deepseek", "https://api.deepseek.com", "DEEPSEEK_API_KEY")
        },
        Endpoint {
            name: "ollama".into(),
            base_url: "http://localhost:11434/v1".into(),
            local: true,
            ollama: true,
            ..Endpoint::default()
        },
        Endpoint {
            name: "lmstudio".into(),
            base_url: "http://localhost:1234/v1".into(),
            local: true,
            lmstudio: true,
            ..Endpoint::default()
        },
    ]
}

/// Whether a preset endpoint runs on this machine, whatever the configuration says of it.
pub fn is_local_endpoint(name: &str) -> bool {
    presets()
        .iter()
        .any(|endpoint| endpoint.name == name && endpoint.local)
}

/// The presets, overridden field by field by the `endpoints` of the configuration, and the
/// endpoints it adds.
pub fn endpoints(configured: &Map<String, Value>) -> Result<Vec<Endpoint>, String> {
    let mut all = presets();
    for (name, value) in configured {
        let valid = split_endpoint(&format!("{name}/model")).is_some();
        if !valid {
            return Err(format!(
                "endpoint '{name}': the name must be lowercase letters, digits, '-' or '_'"
            ));
        }
        let Value::Object(fields) = value else {
            return Err(format!("endpoint '{name}' must be an object"));
        };
        let position = all.iter().position(|endpoint| endpoint.name == *name);
        let mut merged = match position {
            Some(position) => json!(all[position]),
            None => json!({}),
        };
        merged
            .as_object_mut()
            .expect("an endpoint serializes to an object")
            .extend(fields.clone());
        let mut endpoint: Endpoint = serde_json::from_value(merged)
            .map_err(|error| format!("endpoint '{name}': {error}"))?;
        endpoint.name = name.clone();
        if endpoint.base_url.is_empty() {
            return Err(format!("endpoint '{name}' has no base_url"));
        }
        match position {
            Some(position) => all[position] = endpoint,
            None => all.push(endpoint),
        }
    }
    Ok(all)
}

#[derive(Debug, Clone)]
pub struct CompatConfig {
    pub endpoints: Vec<Endpoint>,
    /// Where the keys named by `api_key_env` are looked up.
    pub env: HashMap<String, String>,
}

impl Default for CompatConfig {
    fn default() -> Self {
        Self {
            endpoints: presets(),
            env: std::env::vars().collect(),
        }
    }
}

/// What an Ollama server says about a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probed {
    /// The context window: the `num_ctx` of the Modelfile, else the one the model was trained
    /// with.
    pub context: Option<u64>,
    /// The Modelfile sets `num_ctx`. Without it Ollama serves the model with its own default
    /// (4096 tokens unless `OLLAMA_CONTEXT_LENGTH` is set), whatever the model could hold.
    pub num_ctx_set: bool,
    /// The model can call tools; unknown on a server that does not report capabilities.
    pub tools: Option<bool>,
    /// The model reads images (`vision`); unknown on a server that does not report capabilities.
    pub vision: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct CompatProvider {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    config: CompatConfig,
    http: reqwest::Client,
    /// The probe of each `endpoint/model`, read by `capabilities`.
    probed: Mutex<HashMap<String, Probed>>,
}

impl CompatProvider {
    pub fn new() -> Self {
        Self::with_config(CompatConfig::default())
    }

    pub fn with_config(config: CompatConfig) -> Self {
        let http = crate::network::client()
            .build()
            .expect("the TLS backend initializes");
        Self {
            inner: Arc::new(Inner {
                config,
                http,
                probed: Mutex::default(),
            }),
        }
    }

    /// Asks an Ollama endpoint about `model` (`ollama/qwen3`) and keeps the answer for
    /// `capabilities`. `None` for any other endpoint, and when the server does not answer: the
    /// request then reports the problem.
    pub async fn probe(&self, model: &str) -> Option<Probed> {
        let (endpoint, name) = self.inner.resolve(model).ok()?;
        if !endpoint.ollama && !endpoint.lmstudio {
            return None;
        }
        let base = endpoint.base_url.trim_end_matches('/');
        let origin = base.strip_suffix("/v1").unwrap_or(base);
        let request = match endpoint.lmstudio {
            true => self
                .inner
                .http
                .get(format!("{origin}/api/v0/models/{name}")),
            false => self
                .inner
                .http
                .post(format!("{origin}/api/show"))
                .header("content-type", "application/json")
                .body(json!({ "model": name }).to_string()),
        };
        let response = request
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let show: Value = serde_json::from_str(&response.text().await.ok()?).ok()?;
        let probed = match endpoint.lmstudio {
            true => read_lmstudio(&show),
            false => read_show(&show),
        };
        self.inner
            .probed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(model.into(), probed);
        Some(probed)
    }
}

impl Default for CompatProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// The reply of LM Studio's `/api/v0/models/<id>`: `loaded_context_length` is the context the
/// model is loaded with, `max_context_length` the one it could hold, `capabilities` lists
/// `tool_use`.
fn read_lmstudio(model: &Value) -> Probed {
    Probed {
        context: model["loaded_context_length"]
            .as_u64()
            .or(model["max_context_length"].as_u64()),
        num_ctx_set: true,
        tools: model["capabilities"]
            .as_array()
            .map(|all| all.iter().any(|name| name == "tool_use")),
        vision: model["type"].as_str().map(|kind| kind == "vlm"),
    }
}

/// The reply of Ollama's `/api/show`: `parameters` is the text of the Modelfile parameters
/// (`num_ctx 8192`), `model_info` holds `<architecture>.context_length`, `capabilities` lists
/// what the model can do (`completion`, `tools`, `vision`, `thinking`...).
fn read_show(show: &Value) -> Probed {
    let can = |capability: &str| {
        show["capabilities"]
            .as_array()
            .map(|all| all.iter().any(|name| name == capability))
    };
    let num_ctx = show["parameters"]
        .as_str()
        .into_iter()
        .flat_map(str::lines)
        .find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next() == Some("num_ctx")).then(|| words.next()?.parse::<u64>().ok())?
        });
    let trained = show["model_info"].as_object().and_then(|info| {
        info.iter()
            .find(|(key, _)| key.ends_with(".context_length"))
            .and_then(|(_, value)| value.as_u64())
    });
    Probed {
        context: num_ctx.or(trained),
        num_ctx_set: num_ctx.is_some(),
        tools: can("tools"),
        vision: can("vision"),
    }
}

impl Provider for CompatProvider {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let inner = self.inner.clone();
        stream::once(async move {
            let (response, name) = inner.open(&request).await?;
            Ok((response, name))
        })
        .flat_map(|opened| match opened {
            Ok((response, endpoint)) => {
                crate::stream::decode(response, Decoder::new(&endpoint)).boxed()
            }
            Err(error) => stream::once(async move { Err(error) }).boxed(),
        })
        .boxed()
    }

    fn capabilities(&self, model: &str) -> Capabilities {
        let inner = &self.inner;
        let endpoint = inner.resolve(model).ok().map(|(endpoint, _)| endpoint);
        let local = endpoint.is_some_and(|endpoint| endpoint.local);
        let probed = inner
            .probed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(model)
            .copied();
        Capabilities {
            cache: match endpoint.is_some_and(|endpoint| endpoint.cache) {
                true => CacheMode::Automatic,
                false => CacheMode::None,
            },
            // Nothing is assumed of a model nobody has described: no effort, no tools run by the
            // server, and images only where the endpoint declares them, or where Ollama says the
            // model has `vision`.
            images: endpoint.is_some_and(|endpoint| endpoint.images)
                || probed.is_some_and(|probed| probed.vision == Some(true)),
            // A `tool` message of Chat Completions holds text only.
            tool_result_media: false,
            max_context: probed
                .and_then(|probed| probed.context)
                .unwrap_or(match local {
                    true => 8_192,
                    false => 128_000,
                }),
            ..Capabilities::default()
        }
    }
}

impl Inner {
    /// The endpoint a model names, and the model name the server knows it by.
    fn resolve<'a>(&'a self, model: &'a str) -> Result<(&'a Endpoint, &'a str), ProviderError> {
        let known = || {
            self.config
                .endpoints
                .iter()
                .map(|endpoint| endpoint.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let invalid = |message: String| ProviderError {
            kind: ErrorKind::InvalidRequest,
            message,
        };
        let (name, model) = split_endpoint(model).ok_or_else(|| {
            invalid(format!(
                "'{model}' does not name an endpoint: write endpoint/model (known endpoints: {})",
                known()
            ))
        })?;
        let endpoint = self
            .config
            .endpoints
            .iter()
            .find(|endpoint| endpoint.name == name)
            .ok_or_else(|| {
                invalid(format!(
                    "unknown endpoint '{name}' (known: {}); add it to \"endpoints\" in tmrw.jsonc",
                    known()
                ))
            })?;
        if !endpoint.models.is_empty() && !endpoint.models.iter().any(|known| known == model) {
            return Err(invalid(format!(
                "endpoint '{name}' does not list the model '{model}' (it lists: {})",
                endpoint.models.join(", ")
            )));
        }
        Ok((endpoint, model))
    }

    /// Sends the request; returns the response and the name of the endpoint that serves it.
    async fn open(&self, request: &Request) -> Result<(reqwest::Response, String), ProviderError> {
        let (endpoint, model) = self.resolve(&request.model)?;
        let key = match &endpoint.api_key_env {
            None => None,
            Some(variable) => Some(
                self.config
                    .env
                    .get(variable)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| ProviderError {
                        kind: ErrorKind::Auth,
                        message: format!(
                            "endpoint '{}' needs a key: set {variable} in the environment",
                            endpoint.name
                        ),
                    })?,
            ),
        };
        let response = body(endpoint, model, request)
            .attach(
                self.http
                    .post(format!(
                        "{}/chat/completions",
                        endpoint.base_url.trim_end_matches('/')
                    ))
                    .headers(headers(key.map(String::as_str))),
            )
            .send()
            .await
            .map_err(|error| unreachable_endpoint(endpoint, error))?;
        let status = response.status();
        if status.is_success() {
            return Ok((response, endpoint.name.clone()));
        }
        let text = response
            .text()
            .await
            .map_err(|error| unreachable_endpoint(endpoint, error))?;
        let body = serde_json::from_str::<Value>(&text).unwrap_or_default();
        let mut error = api_error(&body);
        if error.message.is_empty() {
            error.message = text.chars().take(300).collect();
        }
        let mut mapped = map_error(Some(status.as_u16()), &error);
        if status.as_u16() == 404 && endpoint.ollama {
            mapped
                .message
                .push_str(&format!(" (try `ollama pull {model}`)"));
        }
        mapped.message = format!("endpoint '{}': {}", endpoint.name, mapped.message);
        Err(mapped)
    }
}

fn unreachable_endpoint(endpoint: &Endpoint, error: reqwest::Error) -> ProviderError {
    let connect = error.is_connect();
    let mut mapped = network_error(error);
    mapped.message = match (connect, endpoint.local) {
        (true, true) => format!(
            "cannot reach endpoint '{}' at {}: is the server running? ({})",
            endpoint.name, endpoint.base_url, mapped.message
        ),
        _ => format!("endpoint '{}': {}", endpoint.name, mapped.message),
    };
    mapped
}

fn headers(key: Option<&str>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut set = |name: &'static str, value: &str, sensitive: bool| {
        // A value that is not valid is sent empty and the server answers 401 instead of this
        // client panicking.
        let mut value = HeaderValue::from_str(value).unwrap_or(HeaderValue::from_static(""));
        value.set_sensitive(sensitive);
        headers.insert(HeaderName::from_static(name), value);
    };
    set("content-type", "application/json", false);
    set("accept", "text/event-stream", false);
    set(
        "user-agent",
        &format!("tmrw/{}", env!("CARGO_PKG_VERSION")),
        false,
    );
    if let Some(key) = key {
        set("authorization", &format!("Bearer {key}"), true);
    }
    headers
}

/// The body of a request, for the benches and the tests.
#[cfg(any(test, feature = "bench"))]
pub(crate) fn request_body(endpoint: &Endpoint, model: &str, request: &Request) -> Body {
    body(endpoint, model, request)
}

fn body(endpoint: &Endpoint, model: &str, request: &Request) -> Body {
    let tools = request.tools.written(&Tools(Referenced::of(request)));
    let mut body = json!({
        "model": model,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if request.max_tokens > 0 {
        body["max_tokens"] = request.max_tokens.into();
    }
    let format = Plain(ChatMessages {
        short_ids: endpoint.short_tool_ids,
    });
    let history = request
        .messages
        .prefix(&format, None, request.messages.len());
    let top = Top::from(body).with("tools", tools.as_ref().clone());
    Body::new(top, "messages", |body| {
        if !request.system.is_empty() {
            let system = json!({ "role": "system", "content": request.system });
            body.item([Bytes::from(joined(vec![system]))]);
        }
        body.runs(&history.runs);
    })
}

/// The tools as Chat Completions takes them: functions, the deferred ones only once referenced. The
/// tools a provider runs itself are not sent.
#[derive(Clone, PartialEq)]
struct Tools(Referenced);

impl ToolFormat for Tools {
    type Wire = Option<Canonical>;

    fn write(&self, specs: &[ToolSpec]) -> Option<Canonical> {
        shared::array(
            self.0
                .sent(specs)
                .filter(|tool| !tool.is_server())
                .map(|tool| {
                    let mut parameters = tool.input_schema.clone();
                    if let Some(schema) = parameters.as_object_mut() {
                        schema.remove("$schema");
                    }
                    json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": parameters,
                        },
                    })
                })
                .collect(),
        )
    }
}

/// The Chat Completions way of writing a message, with the ids of tool calls as the endpoint
/// takes them.
struct ChatMessages {
    short_ids: bool,
}

impl WireFormat for ChatMessages {
    type Variant = bool;

    fn variant(&self) -> bool {
        self.short_ids
    }

    fn translate(&self, message: &Message) -> Fragment {
        messages(self.short_ids, message).into()
    }
}

/// A message as Chat Completions messages, comma-separated. Tool results are messages of their
/// own, and come before the text of the user message that carried them. Thinking is not sent
/// back: no server of the family takes it.
fn messages(short_ids: bool, message: &Message) -> String {
    let id = |id: &str| match short_ids {
        true => short_id(id),
        false => id.to_owned(),
    };
    let mut messages = Vec::new();
    let mut text = Vec::new();
    let mut calls = Vec::new();
    // The system messages of the middle of a conversation are Anthropic's.
    if message.role == Role::System {
        return String::new();
    }
    for block in &message.content {
        match block {
            ContentBlock::Text { text: part, .. } if !part.is_empty() => text.push(part.as_str()),
            ContentBlock::ToolUse {
                id: call_id,
                name,
                input,
            } => calls.push(json!({
                "id": id(call_id),
                "type": "function",
                "function": { "name": name, "arguments": input.to_string() },
            })),
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            } => messages.push(json!({
                "role": "tool",
                "tool_call_id": id(tool_use_id),
                "content": content.text(),
            })),
            _ => {}
        }
    }
    match message.role {
        Role::User if message.content.iter().any(is_image) => {
            messages.push(json!({ "role": "user", "content": user_parts(message) }));
        }
        Role::User if !text.is_empty() => {
            messages.push(json!({ "role": "user", "content": text.join("\n\n") }));
        }
        Role::Assistant if !text.is_empty() || !calls.is_empty() => {
            let mut assistant = json!({ "role": "assistant", "content": text.join("\n\n") });
            if !calls.is_empty() {
                assistant["tool_calls"] = calls.into();
            }
            messages.push(assistant);
        }
        _ => {}
    }
    joined(messages)
}

fn is_image(block: &ContentBlock) -> bool {
    matches!(block, ContentBlock::Image { .. })
}

/// The text and the images of a user message as the typed parts Chat Completions takes, in the
/// order of the blocks.
fn user_parts(message: &Message) -> Vec<Value> {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } if !text.is_empty() => {
                Some(json!({ "type": "text", "text": text }))
            }
            ContentBlock::Image { source } => Some(json!({
                "type": "image_url",
                "image_url": { "url": source.data_url() },
            })),
            _ => None,
        })
        .collect()
}

/// Nine letters and digits derived from the id, the same each time it is asked.
fn short_id(id: &str) -> String {
    Sha256::digest(id.as_bytes())
        .iter()
        .take(5)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()[..9]
        .to_owned()
}

/// What a server reports about a failure. The shapes vary: `{"error": {"message", "code",
/// "type"}}` (OpenAI, OpenRouter, Ollama), `{"error": "text"}` (some local servers), and
/// `{"message", "type"}` at the top level (Mistral).
#[derive(Debug, Default)]
pub(crate) struct ApiError {
    code: String,
    message: String,
}

pub(crate) fn api_error(body: &Value) -> ApiError {
    let error = match body["error"].is_object() {
        true => &body["error"],
        false => body,
    };
    let text = |value: &Value| match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    };
    let code = [&error["code"], &error["type"]]
        .into_iter()
        .map(text)
        .find(|code| !code.is_empty())
        .unwrap_or_default();
    let message = [&error["message"], &body["error"], &body["detail"]]
        .into_iter()
        .map(text)
        .find(|message| !message.is_empty())
        .unwrap_or_default();
    ApiError { code, message }
}

pub(crate) fn map_error(status: Option<u16>, error: &ApiError) -> ProviderError {
    let code = error.code.as_str();
    let kind = match (status, code) {
        // OpenRouter answers 402 when the credits are spent.
        (Some(402), _) | (_, "insufficient_quota" | "insufficient_credits") => {
            ErrorKind::QuotaExhausted
        }
        (Some(401 | 403), _) | (_, "invalid_api_key" | "authentication_error") => ErrorKind::Auth,
        (Some(429), _) | (_, "rate_limit_exceeded" | "rate_limit_error") => ErrorKind::RateLimited,
        (Some(503 | 529), _) | (_, "overloaded_error" | "server_is_overloaded") => {
            ErrorKind::Overloaded
        }
        (Some(400..=499), _) | (_, "invalid_request_error" | "context_length_exceeded") => {
            ErrorKind::InvalidRequest
        }
        _ => ErrorKind::Server,
    };
    let message = match (error.message.is_empty(), code.is_empty()) {
        (false, _) => error.message.clone(),
        (true, false) => code.to_owned(),
        (true, true) => "unknown error".into(),
    };
    ProviderError {
        kind,
        message: match status {
            Some(status) => format!("HTTP {status}: {message}"),
            None => message,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_overridden_field_by_field_and_new_endpoints_are_added() {
        let configured = json!({
            "ollama": { "base_url": "http://gpu-box:11434/v1" },
            "vllm": { "base_url": "http://localhost:8000/v1", "local": true, "models": ["qwen"] },
        });
        let all = endpoints(configured.as_object().unwrap()).unwrap();
        let ollama = all.iter().find(|e| e.name == "ollama").unwrap();
        assert_eq!(ollama.base_url, "http://gpu-box:11434/v1");
        assert!(ollama.local && ollama.ollama);
        let vllm = all.iter().find(|e| e.name == "vllm").unwrap();
        assert!(vllm.local && !vllm.ollama);
        assert_eq!(vllm.models, ["qwen"]);
        assert_eq!(all.len(), 6);
    }

    #[test]
    fn a_bad_endpoint_is_refused_with_its_name() {
        let refuse = |configured: Value| endpoints(configured.as_object().unwrap()).unwrap_err();
        assert!(refuse(json!({ "x": {} })).contains("no base_url"));
        assert!(refuse(json!({ "X y": { "base_url": "http://a" } })).contains("'X y'"));
        assert!(refuse(json!({ "x": { "base_url": 3 } })).contains("endpoint 'x'"));
        assert!(refuse(json!({ "x": [] })).contains("must be an object"));
    }

    #[test]
    fn ollama_show_gives_the_context_window_and_the_tool_capability() {
        let trained = read_show(&json!({
            "model_info": { "general.architecture": "qwen2", "qwen2.context_length": 32768 },
            "capabilities": ["completion", "tools"],
        }));
        assert_eq!(
            trained,
            Probed {
                context: Some(32_768),
                num_ctx_set: false,
                tools: Some(true),
                vision: Some(false),
            }
        );
        let seeing = read_show(&json!({ "capabilities": ["completion", "vision"] }));
        assert_eq!(seeing.vision, Some(true));
        assert_eq!(seeing.tools, Some(false));
        let configured = read_show(&json!({
            "parameters": "stop \"<|im_end|>\"\nnum_ctx                        16384\n",
            "model_info": { "llama.context_length": 131072 },
            "capabilities": ["completion"],
        }));
        assert_eq!(configured.context, Some(16_384));
        assert!(configured.num_ctx_set);
        assert_eq!(configured.tools, Some(false));
        assert_eq!(read_show(&json!({})).tools, None);
        assert_eq!(read_show(&json!({})).vision, None);
    }

    #[test]
    fn short_ids_are_stable_and_nine_alphanumerics() {
        let id = short_id("toolu_01ABCdef");
        assert_eq!(id.len(), 9);
        assert!(id.chars().all(|ch| ch.is_ascii_alphanumeric()));
        assert_eq!(id, short_id("toolu_01ABCdef"));
        assert_ne!(id, short_id("toolu_01ABCdeg"));
    }
}
