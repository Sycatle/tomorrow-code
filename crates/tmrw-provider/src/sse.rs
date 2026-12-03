//! Server-sent events framing and decoding of the Anthropic streaming wire format.

use crate::context_management::AppliedEdit;
use crate::{
    Citations, ContentBlock, ErrorKind, Message, ProviderError, Role, StopReason, StreamEvent,
    Usage,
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
        /// After a mid-stream fallback, the one that counts.
        input_transformations: Option<Vec<Value>>,
        /// What the API did to the context it read, with the `context-management` beta.
        #[serde(default)]
        context_management: Value,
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
    /// What the API did to the blocks it was sent; present with the `thinking-binding-controls`
    /// beta header. Entries are read as JSON: one of a shape not known yet must not end the stream.
    #[serde(default)]
    input_transformations: Vec<Value>,
}

#[derive(Default, Deserialize)]
struct WireUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_creation: Option<WireCacheCreation>,
    server_tool_use: Option<WireServerToolUse>,
    /// One entry per sampling iteration, which the compaction beta adds to `usage`.
    /// <https://platform.claude.com/docs/en/build-with-claude/compaction-threshold#understanding-usage>
    iterations: Option<Vec<WireIteration>>,
}

/// An entry of `usage.iterations`: `compaction` for the sampling that wrote a summary, `message`
/// for the others. Only what the documentation lists is read.
#[derive(Deserialize)]
struct WireIteration {
    #[serde(default, rename = "type")]
    kind: String,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct WireServerToolUse {
    web_search_requests: Option<u64>,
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
        #[serde(default)]
        citations: Citations,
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
    ServerToolUse {
        id: String,
        name: String,
    },
    /// Arrives whole in its `content_block_start`: no delta follows.
    WebSearchToolResult {
        tool_use_id: String,
        content: Value,
    },
    /// Arrives whole in its `content_block_start`.
    AdvisorToolResult {
        tool_use_id: String,
        content: Value,
    },
    /// The summary of the compaction at a threshold: empty here, in one `compaction_delta`
    /// after, `null` when the compaction wrote none.
    Compaction {
        #[serde(default)]
        content: Option<String>,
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
    /// One more source the text cites, before the text that cites it.
    CitationsDelta {
        citation: Value,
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
    /// The whole summary, in one delta.
    CompactionDelta {
        #[serde(default)]
        content: Option<String>,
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

/// A block being assembled. Block kinds the contract has no variant for (redacted thinking, ...)
/// are tracked as `Skipped` so their deltas are dropped.
enum Partial {
    Text {
        text: String,
        citations: Citations,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
        json: String,
    },
    ServerToolUse {
        id: String,
        name: String,
        json: String,
    },
    Compaction(Option<String>),
    Done(ContentBlock),
    Skipped,
}

#[derive(Default)]
pub(crate) struct Decoder {
    usage: Usage,
    stop_reason: Option<StopReason>,
    partials: BTreeMap<usize, Partial>,
    blocks: Vec<ContentBlock>,
    prefix_mismatches: usize,
    applied_edits: Vec<AppliedEdit>,
    pub(crate) done: bool,
}

/// The `reason` of an `input_transformations` entry for a thinking block whose prefix is not the
/// one it was signed on, whether the API dropped it (`thinking_dropped`) or let it through
/// (`thinking_mismatch_allowed`). The model and account mismatches are expected, not the client's.
const PREFIX_MISMATCH: &str = "prefix_binding_mismatch";

fn prefix_mismatches(entries: &[Value]) -> usize {
    entries
        .iter()
        .filter(|entry| entry["reason"] == PREFIX_MISMATCH)
        .count()
}

impl Decoder {
    /// The thinking blocks of the request that failed the prefix check, as the response reports
    /// them. Zero without the beta header.
    pub(crate) fn prefix_mismatches(&self) -> usize {
        self.prefix_mismatches
    }

    /// What the API did to the context it read: the edits of `context_management`, from the last
    /// `message_delta`. Empty when it did nothing, or without the beta.
    pub(crate) fn applied_edits(&self) -> &[AppliedEdit] {
        &self.applied_edits
    }

    pub(crate) fn feed(&mut self, data: &str) -> Result<Vec<StreamEvent>, ProviderError> {
        let wire: Wire = serde_json::from_str(data)
            .map_err(|error| server_error(format!("invalid stream event: {error}")))?;
        let mut out = Vec::new();
        match wire {
            Wire::MessageStart { message } => {
                self.prefix_mismatches = prefix_mismatches(&message.input_transformations);
                self.merge_usage(message.usage);
                out.push(StreamEvent::Started { usage: self.usage });
            }
            Wire::ContentBlockStart {
                index,
                content_block,
            } => {
                let partial = match content_block {
                    WireBlock::Text { text, citations } => Partial::Text { text, citations },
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
                    WireBlock::ServerToolUse { id, name } => Partial::ServerToolUse {
                        id,
                        name,
                        json: String::new(),
                    },
                    WireBlock::WebSearchToolResult {
                        tool_use_id,
                        content,
                    } => Partial::Done(ContentBlock::WebSearchToolResult {
                        tool_use_id,
                        content,
                    }),
                    WireBlock::AdvisorToolResult {
                        tool_use_id,
                        content,
                    } => Partial::Done(ContentBlock::AdvisorToolResult {
                        tool_use_id,
                        content,
                    }),
                    WireBlock::Compaction { content } => Partial::Compaction(content),
                    WireBlock::Unknown => Partial::Skipped,
                };
                self.partials.insert(index, partial);
            }
            Wire::ContentBlockDelta { index, delta } => {
                match (self.partials.get_mut(&index), delta) {
                    (Some(Partial::Text { text, .. }), WireDelta::TextDelta { text: more }) => {
                        text.push_str(&more);
                        out.push(StreamEvent::TextDelta { text: more });
                    }
                    (
                        Some(Partial::Text { citations, .. }),
                        WireDelta::CitationsDelta { citation },
                    ) => citations.push(citation),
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
                        Some(Partial::ToolUse { json, .. } | Partial::ServerToolUse { json, .. }),
                        WireDelta::InputJsonDelta { partial_json },
                    ) => json.push_str(&partial_json),
                    (
                        Some(Partial::Compaction(summary)),
                        WireDelta::CompactionDelta { content },
                    ) => *summary = content,
                    _ => {}
                }
            }
            Wire::ContentBlockStop { index } => {
                let block = match self.partials.remove(&index) {
                    Some(Partial::Text { text, citations }) => {
                        Some(ContentBlock::Text { text, citations })
                    }
                    Some(Partial::Thinking {
                        thinking,
                        signature,
                    }) => Some(ContentBlock::Thinking {
                        thinking,
                        signature,
                    }),
                    Some(Partial::ToolUse { id, name, json }) => {
                        let input = tool_input(&name, &json)?;
                        Some(ContentBlock::ToolUse { id, name, input })
                    }
                    Some(Partial::ServerToolUse { id, name, json }) => {
                        let input = tool_input(&name, &json)?;
                        Some(ContentBlock::ServerToolUse { id, name, input })
                    }
                    Some(Partial::Compaction(content)) => {
                        Some(ContentBlock::Compaction { content })
                    }
                    Some(Partial::Done(block)) => Some(block),
                    Some(Partial::Skipped) | None => None,
                };
                if let Some(block) = block {
                    out.push(StreamEvent::BlockDone {
                        block: block.clone(),
                    });
                    self.blocks.push(block);
                }
            }
            Wire::MessageDelta {
                delta,
                usage,
                input_transformations,
                context_management,
            } => {
                if let Some(entries) = input_transformations {
                    self.prefix_mismatches = prefix_mismatches(&entries);
                }
                if !context_management.is_null() {
                    self.applied_edits = AppliedEdit::of(&context_management);
                }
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
        self.usage.web_search_requests = usage
            .server_tool_use
            .and_then(|server| server.web_search_requests)
            .unwrap_or(self.usage.web_search_requests);
        if let Some(iterations) = usage.iterations {
            let compactions = iterations.iter().filter(|entry| entry.kind == "compaction");
            self.usage.compaction_input_tokens = compactions
                .clone()
                .map(|entry| entry.input_tokens.unwrap_or(0))
                .sum();
            self.usage.compaction_output_tokens = compactions
                .map(|entry| entry.output_tokens.unwrap_or(0))
                .sum();
        }
    }
}

fn tool_input(name: &str, json: &str) -> Result<Value, ProviderError> {
    if json.trim().is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    serde_json::from_str(json)
        .map_err(|error| server_error(format!("invalid tool input for {name}: {error}")))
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

    fn mismatches_of(events: &[&str]) -> usize {
        let mut decoder = Decoder::default();
        for data in events {
            decoder.feed(data).unwrap();
        }
        decoder.prefix_mismatches()
    }

    #[test]
    fn the_blocks_that_failed_the_prefix_check_are_counted_from_message_start() {
        let start = r#"{"type":"message_start","message":{"usage":{"input_tokens":10},"input_transformations":[
            {"type":"thinking_dropped","path":"messages.1.content.0","reason":"prefix_binding_mismatch"},
            {"type":"thinking_mismatch_allowed","path":"messages.3.content.0","reason":"prefix_binding_mismatch"},
            {"type":"thinking_dropped","path":"messages.5.content.0","reason":"model_binding_mismatch"},
            {"type":"thinking_dropped","path":"messages.7.content.0","reason":"organization_binding_mismatch"},
            {"type":"something_new"},
            "not even an object"
        ]}}"#;
        let plain = r#"{"type":"message_start","message":{"usage":{"input_tokens":10}}}"#;
        let empty = r#"{"type":"message_start","message":{"input_transformations":[]}}"#;

        assert_eq!(mismatches_of(&[start]), 2);
        assert_eq!(mismatches_of(&[plain]), 0);
        assert_eq!(mismatches_of(&[empty]), 0);
    }

    #[test]
    fn the_final_message_delta_replaces_the_count_after_a_fallback() {
        let start = r#"{"type":"message_start","message":{"input_transformations":[
            {"type":"thinking_dropped","reason":"prefix_binding_mismatch"}]}}"#;
        let delta = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"input_transformations":[
            {"type":"thinking_dropped","reason":"prefix_binding_mismatch"},
            {"type":"thinking_dropped","reason":"prefix_binding_mismatch"},
            {"type":"thinking_dropped","reason":"prefix_binding_mismatch"}]}"#;
        let silent = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#;

        assert_eq!(mismatches_of(&[start, delta]), 3);
        assert_eq!(mismatches_of(&[start, silent]), 1);
    }

    #[test]
    fn web_search_blocks_are_kept_as_the_api_sent_them() {
        let events = [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":1}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Searching."}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{}}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"paris\"}"}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"content_block_start","index":2,"content_block":{"type":"web_search_tool_result","tool_use_id":"srvtoolu_1","content":[{"type":"web_search_result","url":"https://a.test","title":"A","encrypted_content":"EqgfCioI","page_age":null}]}}"#,
            r#"{"type":"content_block_stop","index":2}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"pause_turn"},"usage":{"output_tokens":40,"server_tool_use":{"web_search_requests":1}}}"#,
            r#"{"type":"message_stop"}"#,
        ];
        let mut decoder = Decoder::default();
        let events = events
            .iter()
            .flat_map(|data| decoder.feed(data).unwrap())
            .collect::<Vec<_>>();
        let Some(StreamEvent::MessageDone {
            message,
            usage,
            stop_reason,
        }) = events.last()
        else {
            panic!("no message: {events:?}");
        };
        assert_eq!(usage.web_search_requests, 1);
        assert_eq!(*stop_reason, StopReason::PauseTurn);
        assert_eq!(
            serde_json::to_value(&message.content).unwrap(),
            serde_json::json!([
                { "type": "text", "text": "Searching." },
                {
                    "type": "server_tool_use",
                    "id": "srvtoolu_1",
                    "name": "web_search",
                    "input": { "query": "paris" },
                },
                {
                    "type": "web_search_tool_result",
                    "tool_use_id": "srvtoolu_1",
                    "content": [{
                        "type": "web_search_result",
                        "url": "https://a.test",
                        "title": "A",
                        "encrypted_content": "EqgfCioI",
                        "page_age": null,
                    }],
                },
            ])
        );
    }

    #[test]
    fn the_citations_of_a_text_are_gathered_from_their_deltas_and_sent_back_unchanged() {
        let citation = r#"{"type":"web_search_result_location","url":"https://a.test","title":"A","encrypted_index":"Eo8BCioI","cited_text":"Paris is the capital."}"#;
        let events = [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":1}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"","citations":null}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Plain."}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":"","citations":[]}}"#,
            &format!(
                r#"{{"type":"content_block_delta","index":1,"delta":{{"type":"citations_delta","citation":{citation}}}}}"#
            ),
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"The capital is Paris."}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":40}}"#,
            r#"{"type":"message_stop"}"#,
        ];
        let mut decoder = Decoder::default();
        let events = events
            .iter()
            .flat_map(|data| decoder.feed(data).unwrap())
            .collect::<Vec<_>>();
        let Some(StreamEvent::MessageDone { message, .. }) = events.last() else {
            panic!("no message: {events:?}");
        };
        let ContentBlock::Text { citations, .. } = &message.content[0] else {
            panic!("not a text: {:?}", message.content[0]);
        };
        assert!(citations.is_empty());
        let sent = serde_json::to_value(&message.content).unwrap();
        let citation: Value = serde_json::from_str(citation).unwrap();
        assert_eq!(
            sent,
            serde_json::json!([
                { "type": "text", "text": "Plain." },
                { "type": "text", "text": "The capital is Paris.", "citations": [citation] },
            ])
        );
        let read: Vec<ContentBlock> = serde_json::from_value(sent).unwrap();
        assert_eq!(read, message.content);
    }

    #[test]
    fn a_compaction_block_comes_back_whole_and_the_edits_applied_are_read_without_a_mismatch() {
        let events = [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":50000,"output_tokens":1}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":null}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"compaction_delta","content":"Summary of the work."}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Going on."}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":40},"context_management":{"applied_edits":[
                {"type":"clear_tool_uses_20250919","cleared_tool_uses":4,"cleared_input_tokens":21000},
                {"type":"clear_thinking_20251015","cleared_thinking_turns":0,"cleared_input_tokens":0},
                {"type":"an_edit_not_known_yet"}]}}"#,
            r#"{"type":"message_stop"}"#,
        ];
        let mut decoder = Decoder::default();
        let events = events
            .iter()
            .flat_map(|data| decoder.feed(data).unwrap())
            .collect::<Vec<_>>();
        let Some(StreamEvent::MessageDone { message, .. }) = events.last() else {
            panic!("no message: {events:?}");
        };

        assert_eq!(
            serde_json::to_value(&message.content).unwrap(),
            serde_json::json!([
                { "type": "compaction", "content": "Summary of the work." },
                { "type": "text", "text": "Going on." },
            ])
        );
        assert_eq!(decoder.applied_edits().len(), 3);
        assert_eq!(
            decoder
                .applied_edits()
                .iter()
                .map(crate::context_management::AppliedEdit::cleared_tokens)
                .sum::<u64>(),
            21_000
        );
        assert_eq!(decoder.prefix_mismatches(), 0);
    }

    #[test]
    fn the_compaction_iteration_is_counted_apart_from_the_top_level_usage() {
        let mut decoder = Decoder::default();
        let events = [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":23000,"output_tokens":1}}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":23000,"output_tokens":1000,"iterations":[
                {"type":"compaction","input_tokens":180000,"output_tokens":3500},
                {"type":"message","input_tokens":23000,"output_tokens":1000},
                {"type":"an_iteration_not_known_yet"}]}}"#,
            r#"{"type":"message_stop"}"#,
        ]
        .iter()
        .flat_map(|data| decoder.feed(data).unwrap())
        .collect::<Vec<_>>();
        let Some(StreamEvent::MessageDone { usage, .. }) = events.last() else {
            panic!("no message: {events:?}");
        };

        assert_eq!((usage.input_tokens, usage.output_tokens), (23_000, 1_000));
        assert_eq!(usage.compaction_input_tokens, 180_000);
        assert_eq!(usage.compaction_output_tokens, 3_500);
        assert_eq!(usage.context_tokens(), 23_000);
        let plain = Usage {
            compaction_input_tokens: 0,
            compaction_output_tokens: 0,
            ..*usage
        };
        let extra =
            usage.cost_usd("claude-opus-5-5").unwrap() - plain.cost_usd("claude-opus-5-5").unwrap();
        assert!(extra > 0.0, "the compaction is billed: {extra}");
    }

    #[test]
    fn a_compaction_that_wrote_no_summary_keeps_its_null() {
        let mut decoder = Decoder::default();
        let events = [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":10}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"compaction","content":null}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"compaction"}}"#,
            r#"{"type":"message_stop"}"#,
        ]
        .iter()
        .flat_map(|data| decoder.feed(data).unwrap())
        .collect::<Vec<_>>();
        let Some(StreamEvent::MessageDone { message, .. }) = events.last() else {
            panic!("no message: {events:?}");
        };
        assert_eq!(
            serde_json::to_value(&message.content).unwrap(),
            serde_json::json!([{ "type": "compaction", "content": null }])
        );
    }
}
