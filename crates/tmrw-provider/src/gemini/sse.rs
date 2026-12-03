//! Decoding of the `streamGenerateContent` event stream into [`StreamEvent`]s.
//!
//! Every event is a whole `GenerateContentResponse`: text arrives in fragments, a function call
//! arrives whole in one part, and the usage of the last event is the one that counts. The stream
//! has no terminal event, so the message is built when the body ends.

use super::wire::SIGNATURE_PREFIX;
use super::{api_error, map_api_error};
use crate::stream::Decode;
use crate::{
    ContentBlock, ErrorKind, Message, ProviderError, Role, StopReason, StreamEvent, Usage,
};
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Decoder {
    blocks: Vec<ContentBlock>,
    /// The `finishReason` of the candidate, or the reason the prompt was blocked.
    finish: Option<String>,
    blocked: bool,
    usage: Usage,
    calls: u32,
}

impl Decode for Decoder {
    fn feed(&mut self, data: &str) -> Result<Vec<StreamEvent>, ProviderError> {
        let event: Value = serde_json::from_str(data).map_err(|error| ProviderError {
            kind: ErrorKind::Server,
            message: format!("invalid stream event: {error}"),
        })?;
        // The Code Assist endpoint wraps each response: `{"response": {...}, "traceId": ...}`.
        let event = match event["response"].is_object() {
            true => &event["response"],
            false => &event,
        };
        if event["error"].is_object() {
            return Err(map_api_error(None, &api_error(&event["error"])));
        }
        if let Some(reason) = event["promptFeedback"]["blockReason"].as_str() {
            self.blocked = true;
            self.finish = Some(reason.into());
        }
        if event["usageMetadata"].is_object() {
            self.usage = usage(&event["usageMetadata"]);
        }
        let candidate = &event["candidates"][0];
        let mut events = Vec::new();
        for part in candidate["content"]["parts"]
            .as_array()
            .into_iter()
            .flatten()
        {
            self.part(part, &mut events);
        }
        if let Some(reason) = candidate["finishReason"].as_str() {
            self.finish = Some(reason.into());
        }
        Ok(events)
    }

    fn end(&mut self) -> Result<Vec<StreamEvent>, ProviderError> {
        let Some(reason) = self.finish.take() else {
            return Err(ProviderError {
                kind: ErrorKind::Network,
                message: "the stream ended before a finishReason".into(),
            });
        };
        let has_call = self
            .blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
        let stop_reason = match reason.as_str() {
            _ if self.blocked => StopReason::Refusal,
            // `CONTINUATION`: the per-request token limit stopped a response that is not done.
            "MAX_TOKENS" | "CONTINUATION" => StopReason::MaxTokens,
            "SAFETY"
            | "RECITATION"
            | "BLOCKLIST"
            | "PROHIBITED_CONTENT"
            | "SPII"
            | "IMAGE_SAFETY"
            | "IMAGE_PROHIBITED_CONTENT"
            | "IMAGE_RECITATION"
            | "LANGUAGE"
            | "ESCALATION"
            | "PUP_LIMITED_DISABLED" => StopReason::Refusal,
            "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" | "TOO_MANY_TOOL_CALLS" => {
                return Err(unusable(format!(
                    "the model produced an unusable tool call ({reason})"
                )));
            }
            // Failures of the exchange, reported as server errors. A missing signature points at
            // a history that carries parts no Gemini 3 turn signed; a retry may pass otherwise.
            "MISSING_THOUGHT_SIGNATURE" | "MALFORMED_RESPONSE" | "IMAGE_OTHER" | "NO_IMAGE" => {
                return Err(unusable(format!("the model stopped with {reason}")));
            }
            "STOP" | "OTHER" | "FINISH_REASON_UNSPECIFIED" if has_call => StopReason::ToolUse,
            "STOP" | "OTHER" | "FINISH_REASON_UNSPECIFIED" => StopReason::EndTurn,
            // No guess: a value this client does not know cannot be told from a failure, so the
            // turn ends with an error that names it. Anything that streamed was already shown.
            _ => {
                return Err(unusable(format!(
                    "the stream ended with an unknown finishReason ({reason})"
                )));
            }
        };
        Ok(vec![StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: std::mem::take(&mut self.blocks),
            },
            usage: self.usage,
            stop_reason,
        }])
    }

    fn done(&self) -> bool {
        false
    }
}

impl Decoder {
    fn part(&mut self, part: &Value, events: &mut Vec<StreamEvent>) {
        let signature = part["thoughtSignature"].as_str().filter(|s| !s.is_empty());
        let text = part["text"].as_str().unwrap_or_default();
        if part["thought"].as_bool().unwrap_or(false) {
            if !text.is_empty() {
                events.push(StreamEvent::ThinkingDelta { text: text.into() });
            }
            let signature =
                signature.map_or_else(String::new, |s| format!("{SIGNATURE_PREFIX}{s}"));
            match self.blocks.last_mut() {
                Some(ContentBlock::Thinking {
                    thinking,
                    signature: kept,
                }) if kept.is_empty() => {
                    thinking.push_str(text);
                    *kept = signature;
                }
                _ => self.blocks.push(ContentBlock::Thinking {
                    thinking: text.into(),
                    signature,
                }),
            }
            return;
        }
        // A signature on a part that is not a thought: kept as an empty block that precedes it,
        // so that it goes back where it came from.
        if let Some(signature) = signature {
            self.blocks.push(ContentBlock::Thinking {
                thinking: String::new(),
                signature: format!("{SIGNATURE_PREFIX}{signature}"),
            });
        }
        if let Some(call) = part["functionCall"].as_object() {
            self.calls += 1;
            self.blocks.push(ContentBlock::ToolUse {
                id: call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map_or_else(|| call_id(self.calls), str::to_owned),
                name: call
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                input: call.get("args").cloned().unwrap_or_else(|| json!({})),
            });
            return;
        }
        if text.is_empty() {
            return;
        }
        events.push(StreamEvent::TextDelta { text: text.into() });
        match (self.blocks.last_mut(), signature) {
            (Some(ContentBlock::Text { text: kept, .. }), None) => kept.push_str(text),
            _ => self.blocks.push(ContentBlock::text(text)),
        }
    }
}

fn unusable(message: String) -> ProviderError {
    ProviderError {
        kind: ErrorKind::Server,
        message,
    }
}

/// The API does not always name a call; the id only has to tell the calls of one conversation
/// apart, so that a result finds its call.
fn call_id(ordinal: u32) -> String {
    format!("call_{}{ordinal:02}", super::random_hex(4))
}

/// `promptTokenCount` includes the cached tokens; the contract counts them apart. Tokens spent
/// thinking are billed as output.
fn usage(usage: &Value) -> Usage {
    let count = |name: &str| usage[name].as_u64().unwrap_or_default();
    let cached = count("cachedContentTokenCount");
    Usage {
        input_tokens: (count("promptTokenCount") + count("toolUsePromptTokenCount"))
            .saturating_sub(cached),
        output_tokens: count("candidatesTokenCount") + count("thoughtsTokenCount"),
        cache_read_input_tokens: cached,
        reasoning_tokens: count("thoughtsTokenCount"),
        ..Usage::default()
    }
}
