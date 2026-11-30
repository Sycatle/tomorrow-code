//! Decoding of the OpenAI Responses event stream into [`StreamEvent`]s.
//!
//! Text and reasoning summaries stream as deltas for display. The assembled message is built from
//! the `response.output_item.done` events, which carry each item whole, so no argument or text
//! fragment is ever reassembled here.

use super::{ApiError, COMPACTION_PREFIX, REASONING_PREFIX, map_error};
use crate::{
    ContentBlock, ErrorKind, Message, ProviderError, Role, StopReason, StreamEvent, Usage,
};
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Decoder {
    blocks: Vec<ContentBlock>,
    refused: bool,
    pub(crate) done: bool,
}

impl Decoder {
    pub(crate) fn feed(&mut self, data: &str) -> Result<Vec<StreamEvent>, ProviderError> {
        if data.trim() == "[DONE]" {
            return Ok(Vec::new());
        }
        let event: Value = serde_json::from_str(data)
            .map_err(|error| server_error(format!("invalid stream event: {error}")))?;
        let text = || event["delta"].as_str().filter(|delta| !delta.is_empty());
        Ok(match event["type"].as_str().unwrap_or_default() {
            "response.output_text.delta" | "response.refusal.delta" => text()
                .map(|text| StreamEvent::TextDelta { text: text.into() })
                .into_iter()
                .collect(),
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => text()
                .map(|text| StreamEvent::ThinkingDelta { text: text.into() })
                .into_iter()
                .collect(),
            // Summary parts of one reasoning item are paragraphs.
            "response.reasoning_summary_part.added"
                if event["summary_index"].as_u64().unwrap_or(0) > 0 =>
            {
                vec![StreamEvent::ThinkingDelta {
                    text: "\n\n".into(),
                }]
            }
            "response.output_item.done" => {
                self.item(&event["item"])?;
                Vec::new()
            }
            "response.completed" | "response.incomplete" => {
                self.done = true;
                vec![self.finish(&event["response"])]
            }
            "response.failed" => {
                return Err(map_error(
                    None,
                    &ApiError::from_value(&event["response"]["error"]),
                ));
            }
            // `{"type":"error","error":{...}}`, or the fields at the top level.
            "error" => {
                let error = match event["error"].is_object() {
                    true => &event["error"],
                    false => &event,
                };
                return Err(map_error(None, &ApiError::from_value(error)));
            }
            _ => Vec::new(),
        })
    }

    fn item(&mut self, item: &Value) -> Result<(), ProviderError> {
        match item["type"].as_str().unwrap_or_default() {
            "message" => {
                for part in item["content"].as_array().into_iter().flatten() {
                    let (field, refusal) = match part["type"].as_str() {
                        Some("refusal") => ("refusal", true),
                        _ => ("text", false),
                    };
                    self.refused |= refusal;
                    if let Some(text) = part[field].as_str().filter(|text| !text.is_empty()) {
                        self.blocks.push(ContentBlock::Text { text: text.into() });
                    }
                }
            }
            "function_call" => {
                let arguments = item["arguments"].as_str().unwrap_or_default();
                let input = match arguments.trim() {
                    "" => json!({}),
                    arguments => serde_json::from_str(arguments).map_err(|error| {
                        server_error(format!("the tool arguments are not JSON: {error}"))
                    })?,
                };
                self.blocks.push(ContentBlock::ToolUse {
                    id: item["call_id"].as_str().unwrap_or_default().into(),
                    name: item["name"].as_str().unwrap_or_default().into(),
                    input,
                });
            }
            // Without its encrypted content a reasoning item cannot be sent back to a stateless
            // request, so it is not kept.
            "reasoning" if item["encrypted_content"].is_string() => {
                let summary = item["summary"].as_array().cloned().unwrap_or_default();
                let thinking = summary
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                let carried = json!({
                    "type": "reasoning",
                    "summary": summary,
                    "encrypted_content": item["encrypted_content"],
                });
                self.blocks.push(ContentBlock::Thinking {
                    thinking,
                    signature: format!("{REASONING_PREFIX}{carried}"),
                });
            }
            // What the server compaction wrote: kept as it is, to be sent back in place of the
            // conversation it replaces.
            "compaction" => self.blocks.push(compaction_block(item)),
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, response: &Value) -> StreamEvent {
        let blocks = std::mem::take(&mut self.blocks);
        let reason = response["incomplete_details"]["reason"].as_str();
        let stop_reason = if self.refused || reason == Some("content_filter") {
            StopReason::Refusal
        } else if reason == Some("max_output_tokens") {
            StopReason::MaxTokens
        } else if blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
        {
            StopReason::ToolUse
        } else {
            StopReason::EndTurn
        };
        StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: blocks,
            },
            usage: usage(&response["usage"]),
            stop_reason,
        }
    }
}

/// The block that keeps an item of the server compaction whole: it has no text, and its
/// signature holds the item for [`super::carried_item`] to send back.
pub(super) fn compaction_block(item: &Value) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: String::new(),
        signature: format!("{COMPACTION_PREFIX}{item}"),
    }
}

/// `input_tokens` includes the cached ones; the contract counts them apart.
pub(super) fn usage(usage: &Value) -> Usage {
    let count = |value: &Value| value.as_u64().unwrap_or_default();
    let cached = count(&usage["input_tokens_details"]["cached_tokens"]);
    Usage {
        input_tokens: count(&usage["input_tokens"]).saturating_sub(cached),
        output_tokens: count(&usage["output_tokens"]),
        cache_read_input_tokens: cached,
        ..Usage::default()
    }
}

fn server_error(message: String) -> ProviderError {
    ProviderError {
        kind: ErrorKind::Server,
        message,
    }
}
