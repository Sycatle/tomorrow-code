//! Decoding of a Chat Completions event stream into [`StreamEvent`]s.
//!
//! Servers differ on the details, so the decoder reads what they have in common: `delta.content`
//! for the text, `delta.reasoning_content` or `delta.reasoning` for the thinking, `delta.tool_calls`
//! assembled by `index` (a call whole in one chunk, as Ollama sends it, or arguments in
//! fragments, as OpenAI does), and a `usage` that comes with the last chunk or in a chunk of its
//! own after it. The message is built at `[DONE]`, or when the body ends after a `finish_reason`:
//! some servers repeat the finishing chunk with the usage.

use super::repair;
use crate::stream::Decode;
use crate::{
    ContentBlock, ErrorKind, Message, ProviderError, Role, StopReason, StreamEvent, Usage,
};
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Decoder {
    /// Names of the endpoint, for the messages of a decoding failure.
    endpoint: String,
    text: String,
    calls: Vec<Call>,
    finish: Option<String>,
    usage: Usage,
    done: bool,
    /// Anything at all came from the server: a stream that ends with nothing is an error.
    seen: bool,
}

#[derive(Default)]
struct Call {
    index: u64,
    id: String,
    name: String,
    arguments: String,
}

impl Decoder {
    pub(crate) fn new(endpoint: &str) -> Self {
        Self {
            endpoint: endpoint.into(),
            ..Self::default()
        }
    }

    fn delta(&mut self, delta: &Value, events: &mut Vec<StreamEvent>) {
        if let Some(text) = delta["content"].as_str().filter(|text| !text.is_empty()) {
            self.text.push_str(text);
            events.push(StreamEvent::TextDelta { text: text.into() });
        }
        let reasoning = ["reasoning_content", "reasoning"]
            .iter()
            .find_map(|name| delta[name].as_str().filter(|text| !text.is_empty()));
        if let Some(text) = reasoning {
            events.push(StreamEvent::ThinkingDelta { text: text.into() });
        }
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            self.call(call);
        }
    }

    /// Adds a fragment to the call it belongs to: the last one of the same `index`, unless the
    /// fragment names a different `id`, which makes it a new call (a server that gives every
    /// call index 0).
    fn call(&mut self, fragment: &Value) {
        let id = fragment["id"].as_str().unwrap_or_default();
        let index = fragment["index"]
            .as_u64()
            .unwrap_or_else(|| self.calls.last().map_or(0, |call| call.index));
        let found = self.calls.iter().rposition(|call| {
            call.index == index && (id.is_empty() || call.id.is_empty() || call.id == id)
        });
        let slot = match found {
            Some(slot) => slot,
            None => {
                self.calls.push(Call {
                    index,
                    ..Call::default()
                });
                self.calls.len() - 1
            }
        };
        let call = &mut self.calls[slot];
        if call.id.is_empty() {
            call.id = id.into();
        }
        let function = &fragment["function"];
        if call.name.is_empty() {
            call.name = function["name"].as_str().unwrap_or_default().into();
        }
        match &function["arguments"] {
            Value::String(text) => call.arguments.push_str(text),
            // A server that sends the arguments as an object, not as a string of JSON.
            arguments @ Value::Object(_) => call.arguments = arguments.to_string(),
            _ => {}
        }
    }

    fn finish(&mut self) -> Result<Vec<StreamEvent>, ProviderError> {
        if !self.seen {
            return Err(ProviderError {
                kind: ErrorKind::Network,
                message: format!("endpoint '{}' ended the stream with no data", self.endpoint),
            });
        }
        self.done = true;
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::Text {
                text: std::mem::take(&mut self.text),
            });
        }
        for call in std::mem::take(&mut self.calls) {
            let input = repair::parse_arguments(&call.arguments).unwrap_or_else(|| {
                // The model sees the empty input fail validation, and can try again.
                tracing::warn!(
                    tool = %call.name,
                    "the arguments of the tool call are not JSON and cannot be repaired"
                );
                json!({})
            });
            content.push(ContentBlock::ToolUse {
                id: match call.id.is_empty() {
                    true => format!("call_{}", crate::gemini::random_hex(6)),
                    false => call.id,
                },
                name: call.name,
                input,
            });
        }
        let has_call = content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
        let stop_reason = match self.finish.as_deref() {
            Some("length") => StopReason::MaxTokens,
            Some("content_filter") => StopReason::Refusal,
            _ if has_call => StopReason::ToolUse,
            _ => StopReason::EndTurn,
        };
        Ok(vec![StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content,
            },
            usage: self.usage,
            stop_reason,
        }])
    }
}

impl Decode for Decoder {
    fn feed(&mut self, data: &str) -> Result<Vec<StreamEvent>, ProviderError> {
        if data.trim() == "[DONE]" {
            return self.finish();
        }
        let chunk: Value = serde_json::from_str(data).map_err(|error| ProviderError {
            kind: ErrorKind::Server,
            message: format!(
                "endpoint '{}' sent an invalid stream event: {error}",
                self.endpoint
            ),
        })?;
        self.seen = true;
        if !chunk["error"].is_null() {
            return Err(super::map_error(None, &super::api_error(&chunk)));
        }
        if chunk["usage"].is_object() {
            self.usage = usage(&chunk["usage"]);
        }
        let mut events = Vec::new();
        let choice = &chunk["choices"][0];
        self.delta(&choice["delta"], &mut events);
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = Some(reason.into());
        }
        Ok(events)
    }

    fn end(&mut self) -> Result<Vec<StreamEvent>, ProviderError> {
        if self.finish.is_none() {
            return Err(ProviderError {
                kind: ErrorKind::Network,
                message: format!(
                    "endpoint '{}' ended the stream before a finish_reason",
                    self.endpoint
                ),
            });
        }
        self.finish()
    }

    fn done(&self) -> bool {
        self.done
    }
}

/// `prompt_tokens` includes the cached ones; the contract counts them apart. DeepSeek reports
/// them as `prompt_cache_hit_tokens`, OpenAI and OpenRouter in `prompt_tokens_details`.
fn usage(usage: &Value) -> Usage {
    let count = |value: &Value| value.as_u64().unwrap_or_default();
    let cached = count(&usage["prompt_tokens_details"]["cached_tokens"])
        .max(count(&usage["prompt_cache_hit_tokens"]));
    Usage {
        input_tokens: count(&usage["prompt_tokens"]).saturating_sub(cached),
        output_tokens: count(&usage["completion_tokens"]),
        cache_read_input_tokens: cached,
        ..Usage::default()
    }
}
