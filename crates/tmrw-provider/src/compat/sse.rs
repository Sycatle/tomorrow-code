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
    /// Where the inline tags of a small model put the text being read.
    inline: Inline,
    /// The end of the content that may be the start of a tag, kept until the next chunk.
    held: String,
    /// The body of the `<tool_call>` being read.
    written_call: String,
    /// Anything at all came from the server: a stream that ends with nothing is an error.
    seen: bool,
}

/// What the content stream is inside of: local models write `<think>…</think>` and
/// `<tool_call>{…}</tool_call>` in the text.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Inline {
    #[default]
    Text,
    Think,
    ToolCall,
}

impl Inline {
    const TAGS: [(&'static str, Inline); 2] = [
        ("<think>", Inline::Think),
        ("<tool_call>", Inline::ToolCall),
    ];

    fn close(self) -> &'static str {
        match self {
            Inline::Think => "</think>",
            _ => "</tool_call>",
        }
    }
}

/// The length of the longest suffix of `text` that starts `tag`.
fn partial_tag(text: &str, tag: &str) -> usize {
    (1..tag.len().min(text.len() + 1))
        .rev()
        .find(|&len| {
            text.is_char_boundary(text.len() - len) && tag.starts_with(&text[text.len() - len..])
        })
        .unwrap_or(0)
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
            self.held.push_str(text);
            self.read_inline(false, events);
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

    /// Splits the held content into text, thinking and written tool calls. At the end of the
    /// stream (`last`) what is held is no tag any more and goes out as it is.
    fn read_inline(&mut self, last: bool, events: &mut Vec<StreamEvent>) {
        loop {
            let held = std::mem::take(&mut self.held);
            let (tags, end): (Vec<(&str, Inline)>, Option<&str>) = match self.inline {
                Inline::Text => (Inline::TAGS.to_vec(), None),
                mode => (Vec::new(), Some(mode.close())),
            };
            let found = match end {
                Some(close) => held.find(close).map(|at| (at, close.len(), Inline::Text)),
                None => tags
                    .iter()
                    .filter_map(|&(tag, mode)| held.find(tag).map(|at| (at, tag.len(), mode)))
                    .min_by_key(|(at, ..)| *at),
            };
            let (body, rest, next) = match found {
                Some((at, len, next)) => (&held[..at], &held[at + len..], Some(next)),
                None => {
                    let keep = match last {
                        true => 0,
                        false => match end {
                            Some(close) => partial_tag(&held, close),
                            None => tags
                                .iter()
                                .map(|(tag, _)| partial_tag(&held, tag))
                                .max()
                                .unwrap_or(0),
                        },
                    };
                    let split = held.len() - keep;
                    (&held[..split], &held[split..], None)
                }
            };
            self.emit_inline(body, events);
            let closed = next.is_some();
            if let Some(next) = next {
                if self.inline == Inline::ToolCall {
                    self.finish_written_call();
                }
                self.inline = next;
            }
            self.held = rest.into();
            if !closed || self.held.is_empty() {
                if last && self.inline == Inline::ToolCall {
                    self.finish_written_call();
                }
                return;
            }
        }
    }

    fn emit_inline(&mut self, body: &str, events: &mut Vec<StreamEvent>) {
        if body.is_empty() {
            return;
        }
        match self.inline {
            Inline::Text => {
                self.text.push_str(body);
                events.push(StreamEvent::TextDelta { text: body.into() });
            }
            Inline::Think => events.push(StreamEvent::ThinkingDelta { text: body.into() }),
            Inline::ToolCall => self.written_call.push_str(body),
        }
    }

    /// Turns the written `{"name": …, "arguments": {…}}` into a call; a body that is no JSON
    /// object with a name stays as text, as the model wrote it.
    fn finish_written_call(&mut self) {
        let body = std::mem::take(&mut self.written_call);
        let parsed = repair::parse_arguments(body.trim()).filter(|value| value["name"].is_string());
        let Some(value) = parsed else {
            self.text.push_str(&body);
            return;
        };
        self.calls.push(Call {
            index: self
                .calls
                .iter()
                .map(|call| call.index + 1)
                .max()
                .unwrap_or(0),
            id: String::new(),
            name: value["name"].as_str().unwrap_or_default().into(),
            arguments: match &value["arguments"] {
                Value::String(text) => text.clone(),
                Value::Null => value["parameters"].to_string(),
                arguments => arguments.to_string(),
            },
        });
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
        let mut events = Vec::new();
        self.read_inline(true, &mut events);
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::text(std::mem::take(&mut self.text)));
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
        events.push(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content,
            },
            usage: self.usage,
            stop_reason,
        });
        Ok(events)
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
