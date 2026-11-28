//! Server-sent events framing and decoding of the Anthropic streaming wire format.

use crate::{
    ContentBlock, ErrorKind, Message, ProviderError, Role, StopReason, StreamEvent, Usage,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// Splits a byte stream into SSE data payloads. Chunks may cut lines anywhere.
#[derive(Default)]
pub(crate) struct SseParser {
    buffer: Vec<u8>,
    data: Vec<String>,
}

impl SseParser {
    /// Returns the `data:` payload of every event completed by `chunk`.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(std::mem::take(&mut self.data).join("\n"));
                }
            } else if let Some(value) = line.strip_prefix("data:") {
                self.data
                    .push(value.strip_prefix(' ').unwrap_or(value).to_owned());
            }
            // `event:` is redundant with the `type` field of the payload; comments and other
            // fields are ignored.
        }
        events
    }

    /// Flushes an event the server did not terminate with a blank line.
    pub(crate) fn finish(&mut self) -> Vec<String> {
        self.push(b"\n\n")
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Wire {
    MessageStart {
        message: WireMessage,
    },
    ContentBlockStart {
        index: usize,
        content_block: WireBlock,
    },
    ContentBlockDelta {
        index: usize,
        delta: WireDelta,
    },
    ContentBlockStop {
        index: usize,
    },
    MessageDelta {
        delta: WireMessageDelta,
        #[serde(default)]
        usage: WireUsage,
    },
    MessageStop,
    Ping,
    Error {
        error: WireError,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct WireMessage {
    #[serde(default)]
    usage: WireUsage,
}

#[derive(Default, Deserialize)]
struct WireUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_creation: Option<WireCacheCreation>,
}

#[derive(Deserialize)]
struct WireCacheCreation {
    ephemeral_1h_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireBlock {
    Text {
        #[serde(default)]
        text: String,
    },
    Thinking {
        #[serde(default)]
        thinking: String,
        #[serde(default)]
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireDelta {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        thinking: String,
    },
    SignatureDelta {
        signature: String,
    },
    InputJsonDelta {
        partial_json: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct WireMessageDelta {
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct WireError {
    #[serde(rename = "type", default)]
    pub(crate) kind: String,
    #[serde(default)]
    pub(crate) message: String,
}

/// A block being assembled. Block kinds the contract has no variant for (server tools,
/// redacted thinking, ...) are tracked as `Skipped` so their deltas are dropped.
enum Partial {
    Text(String),
    Thinking {
        thinking: String,
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
        json: String,
    },
    Skipped,
}

#[derive(Default)]
pub(crate) struct Decoder {
    usage: Usage,
    stop_reason: Option<StopReason>,
    partials: BTreeMap<usize, Partial>,
    blocks: Vec<ContentBlock>,
    pub(crate) done: bool,
}

impl Decoder {
    pub(crate) fn feed(&mut self, data: &str) -> Result<Vec<StreamEvent>, ProviderError> {
        let wire: Wire = serde_json::from_str(data)
            .map_err(|error| server_error(format!("invalid stream event: {error}")))?;
        let mut out = Vec::new();
        match wire {
            Wire::MessageStart { message } => self.merge_usage(message.usage),
            Wire::ContentBlockStart {
                index,
                content_block,
            } => {
                let partial = match content_block {
                    WireBlock::Text { text } => Partial::Text(text),
                    WireBlock::Thinking {
                        thinking,
                        signature,
                    } => Partial::Thinking {
                        thinking,
                        signature,
                    },
                    WireBlock::ToolUse { id, name } => Partial::ToolUse {
                        id,
                        name,
                        json: String::new(),
                    },
                    WireBlock::Unknown => Partial::Skipped,
                };
                self.partials.insert(index, partial);
            }
            Wire::ContentBlockDelta { index, delta } => {
                match (self.partials.get_mut(&index), delta) {
                    (Some(Partial::Text(text)), WireDelta::TextDelta { text: more }) => {
                        text.push_str(&more);
                        out.push(StreamEvent::TextDelta { text: more });
                    }
                    (
                        Some(Partial::Thinking { thinking, .. }),
                        WireDelta::ThinkingDelta { thinking: more },
                    ) => {
                        thinking.push_str(&more);
                        out.push(StreamEvent::ThinkingDelta { text: more });
                    }
                    (
                        Some(Partial::Thinking { signature, .. }),
                        WireDelta::SignatureDelta { signature: more },
                    ) => signature.push_str(&more),
                    (
                        Some(Partial::ToolUse { json, .. }),
                        WireDelta::InputJsonDelta { partial_json },
                    ) => json.push_str(&partial_json),
                    _ => {}
                }
            }
            Wire::ContentBlockStop { index } => {
                let block = match self.partials.remove(&index) {
                    Some(Partial::Text(text)) => Some(ContentBlock::Text { text }),
                    Some(Partial::Thinking {
                        thinking,
                        signature,
                    }) => Some(ContentBlock::Thinking {
                        thinking,
                        signature,
                    }),
                    Some(Partial::ToolUse { id, name, json }) => {
                        let input = if json.trim().is_empty() {
                            Value::Object(Default::default())
                        } else {
                            serde_json::from_str(&json).map_err(|error| {
                                server_error(format!("invalid tool input for {name}: {error}"))
                            })?
                        };
                        Some(ContentBlock::ToolUse { id, name, input })
                    }
                    Some(Partial::Skipped) | None => None,
                };
                self.blocks.extend(block);
            }
            Wire::MessageDelta { delta, usage } => {
                self.merge_usage(usage);
                self.stop_reason = delta.stop_reason.as_deref().map(stop_reason);
            }
            Wire::MessageStop => {
                self.done = true;
                out.push(StreamEvent::MessageDone {
                    message: Message {
                        role: Role::Assistant,
                        content: std::mem::take(&mut self.blocks),
                    },
                    usage: self.usage,
                    stop_reason: self.stop_reason.take().unwrap_or(StopReason::EndTurn),
                });
            }
            Wire::Error { error } => return Err(crate::anthropic::map_api_error(None, &error)),
            Wire::Ping | Wire::Unknown => {}
        }
        Ok(out)
    }

    /// `message_delta` usage is cumulative; only fields it carries override the running total.
    fn merge_usage(&mut self, usage: WireUsage) {
        self.usage.input_tokens = usage.input_tokens.unwrap_or(self.usage.input_tokens);
        self.usage.output_tokens = usage.output_tokens.unwrap_or(self.usage.output_tokens);
        self.usage.cache_read_input_tokens = usage
            .cache_read_input_tokens
            .unwrap_or(self.usage.cache_read_input_tokens);
        self.usage.cache_creation_input_tokens = usage
            .cache_creation_input_tokens
            .unwrap_or(self.usage.cache_creation_input_tokens);
        self.usage.cache_creation_1h_input_tokens = usage
            .cache_creation
            .and_then(|split| split.ephemeral_1h_input_tokens)
            .unwrap_or(self.usage.cache_creation_1h_input_tokens);
    }
}

/// Newer stop reasons the contract does not model end the turn like `end_turn` does, except a
/// full context window, which is a length stop.
fn stop_reason(raw: &str) -> StopReason {
    match raw {
        "tool_use" => StopReason::ToolUse,
        "max_tokens" | "model_context_window_exceeded" => StopReason::MaxTokens,
        "stop_sequence" => StopReason::StopSequence,
        "pause_turn" => StopReason::PauseTurn,
        "refusal" => StopReason::Refusal,
        _ => StopReason::EndTurn,
    }
}

pub(crate) fn server_error(message: String) -> ProviderError {
    ProviderError {
        kind: ErrorKind::Server,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../tests/fixtures/message_tools.sse");

    fn decode(chunk_size: usize) -> Vec<StreamEvent> {
        let mut parser = SseParser::default();
        let mut decoder = Decoder::default();
        let mut events = Vec::new();
        for chunk in FIXTURE.as_bytes().chunks(chunk_size) {
            for data in parser.push(chunk) {
                events.extend(decoder.feed(&data).unwrap());
            }
        }
        assert!(parser.finish().is_empty());
        events
    }

    #[test]
    fn framing_is_independent_of_chunk_boundaries() {
        let whole = decode(FIXTURE.len());
        assert_eq!(decode(1), whole);
        assert_eq!(decode(7), whole);
    }

    #[test]
    fn crlf_and_unterminated_last_event() {
        let mut parser = SseParser::default();
        let mut events = parser.push(b"event: ping\r\ndata: {\"a\":1}\r\n\r\ndata: tail");
        events.extend(parser.finish());
        assert_eq!(events, ["{\"a\":1}", "tail"]);
    }
}
