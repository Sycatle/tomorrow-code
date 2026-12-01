//! `--include-partial-messages`: the events of the API's stream, rebuilt from what the core gives
//! (the text and thinking deltas as they come, then the whole message), as Claude Code prints them
//! in `stream_event` lines.

use serde_json::{Value, json};
use tmrw_provider::{ContentBlock, Message, StopReason, Usage};

use super::output;

/// What a delta adds to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Thinking,
}

impl Kind {
    fn block(self) -> Value {
        match self {
            Self::Text => json!({ "type": "text", "text": "" }),
            Self::Thinking => json!({ "type": "thinking", "thinking": "", "signature": "" }),
        }
    }

    fn delta(self, text: &str) -> Value {
        match self {
            Self::Text => json!({ "type": "text_delta", "text": text }),
            Self::Thinking => json!({ "type": "thinking_delta", "thinking": text }),
        }
    }
}

/// The message being streamed: its id, which its `assistant` lines share, and its open block.
pub struct Partial {
    message_id: Option<String>,
    open: Option<Kind>,
    /// The index of the next block.
    next: usize,
    /// What the deltas streamed, one entry per block they opened, in order.
    streamed: Vec<(Kind, String)>,
}

impl Partial {
    pub fn new() -> Self {
        Self {
            message_id: None,
            open: None,
            next: 0,
            streamed: Vec::new(),
        }
    }

    /// The events of a delta: the start of the message and of the block when they are new.
    pub fn delta(&mut self, model: &str, kind: Kind, text: &str) -> Vec<(String, Value)> {
        let mut events = self.start(model);
        if self.open != Some(kind) {
            events.extend(self.close());
            events.push(json!({
                "type": "content_block_start",
                "index": self.next,
                "content_block": kind.block(),
            }));
            self.open = Some(kind);
            self.next += 1;
            self.streamed.push((kind, String::new()));
        }
        if let Some((_, streamed)) = self.streamed.last_mut() {
            streamed.push_str(text);
        }
        events.push(json!({
            "type": "content_block_delta",
            "index": self.next - 1,
            "delta": kind.delta(text),
        }));
        self.tagged(events)
    }

    /// The events that end the message, and its id. The blocks of the message are taken in order:
    /// one the deltas streamed keeps its index; one they did not (tool calls, server tool results,
    /// a text the provider did not stream) is given whole under the next index, a tool input in one
    /// `input_json_delta`. The provider's stream does not mark where a block starts: two texts with
    /// only a server tool between them were streamed as one block, which they stay.
    pub fn finish(
        &mut self,
        model: &str,
        message: &Message,
        usage: &Usage,
        stop_reason: &StopReason,
    ) -> (String, Vec<(String, Value)>) {
        let mut events = self.start(model);
        events.extend(self.close());
        let mut streamed = std::mem::take(&mut self.streamed).into_iter().peekable();
        for block in &message.content {
            let index = self.next;
            match block {
                ContentBlock::Text { text } | ContentBlock::Thinking { thinking: text, .. } => {
                    let kind = match block {
                        ContentBlock::Text { .. } => Kind::Text,
                        _ => Kind::Thinking,
                    };
                    // The deltas gave it, alone or with the blocks of its kind that follow.
                    if let Some((open, rest)) = streamed.peek_mut()
                        && *open == kind
                        && let Some(after) = rest.strip_prefix(text.as_str())
                    {
                        *rest = after.to_owned();
                        if rest.is_empty() {
                            streamed.next();
                        }
                        continue;
                    }
                    events.push(json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": kind.block(),
                    }));
                    events.push(json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": kind.delta(text),
                    }));
                }
                ContentBlock::ToolUse { id, name, input } => {
                    events.push(json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": { "type": "tool_use", "id": id, "name": name, "input": {} },
                    }));
                    events.push(json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": { "type": "input_json_delta", "partial_json": input.to_string() },
                    }));
                }
                other => events.push(json!({
                    "type": "content_block_start",
                    "index": index,
                    "content_block": other,
                })),
            }
            events.push(json!({ "type": "content_block_stop", "index": index }));
            self.next += 1;
        }
        events.push(json!({
            "type": "message_delta",
            "delta": { "stop_reason": stop_reason, "stop_sequence": null },
            "usage": output::usage_json(usage),
        }));
        events.push(json!({ "type": "message_stop" }));
        let events = self.tagged(events);
        let id = self.message_id.take().unwrap_or_default();
        self.next = 0;
        (id, events)
    }

    /// `message_start`, once per message. The usage of the request is not known before the end of
    /// its stream: it is in `message_delta`.
    fn start(&mut self, model: &str) -> Vec<Value> {
        if self.message_id.is_some() {
            return Vec::new();
        }
        let id = message_id();
        let start = json!({
            "type": "message_start",
            "message": {
                "model": model,
                "id": id,
                "type": "message",
                "role": "assistant",
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": output::usage_json(&Usage::default()),
            },
        });
        self.message_id = Some(id);
        vec![start]
    }

    fn close(&mut self) -> Option<Value> {
        self.open
            .take()
            .map(|_| json!({ "type": "content_block_stop", "index": self.next - 1 }))
    }

    fn tagged(&self, events: Vec<Value>) -> Vec<(String, Value)> {
        let id = self.message_id.clone().unwrap_or_default();
        events
            .into_iter()
            .map(|event| (id.clone(), event))
            .collect()
    }
}

/// An id in the API's shape.
pub fn message_id() -> String {
    format!("msg_{}", &crate::session::uuid().replace('-', "")[..24])
}

#[cfg(test)]
mod tests {
    use tmrw_provider::Role;

    use super::*;

    fn types(events: &[(String, Value)]) -> Vec<String> {
        events
            .iter()
            .map(|(_, event)| event["type"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn deltas_open_and_close_their_blocks_and_a_tool_call_comes_whole() {
        let mut partial = Partial::new();
        let mut events = partial.delta("m", Kind::Thinking, "hm");
        events.extend(partial.delta("m", Kind::Text, "he"));
        events.extend(partial.delta("m", Kind::Text, "llo"));
        let message = Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    thinking: "hm".into(),
                    signature: "sig".into(),
                },
                ContentBlock::Text {
                    text: "hello".into(),
                },
                ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "Read".into(),
                    input: json!({ "file_path": "a" }),
                },
            ],
        };
        let (id, end) = partial.finish("m", &message, &Usage::default(), &StopReason::ToolUse);
        events.extend(end);

        assert_eq!(
            types(&events),
            [
                "message_start",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "content_block_start",
                "content_block_delta",
                "content_block_delta",
                "content_block_stop",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "message_delta",
                "message_stop",
            ]
        );
        assert!(events.iter().all(|(message, _)| *message == id));
        assert_eq!(events[8].1["index"], 2);
        assert_eq!(events[9].1["delta"]["partial_json"], r#"{"file_path":"a"}"#);
        assert_eq!(events[11].1["delta"]["stop_reason"], "tool_use");
    }

    #[test]
    fn a_block_the_deltas_did_not_give_takes_the_next_index_in_the_order_of_the_message() {
        let mut partial = Partial::new();
        let mut events = partial.delta("m", Kind::Text, "first");
        let message = Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text {
                    text: "first".into(),
                },
                ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "Read".into(),
                    input: json!({}),
                },
                ContentBlock::Text {
                    text: "second".into(),
                },
            ],
        };
        events.extend(
            partial
                .finish("m", &message, &Usage::default(), &StopReason::ToolUse)
                .1,
        );

        let starts: Vec<(u64, &str)> = events
            .iter()
            .filter(|(_, event)| event["type"] == "content_block_start")
            .map(|(_, event)| {
                (
                    event["index"].as_u64().unwrap(),
                    event["content_block"]["type"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(starts, [(0, "text"), (1, "tool_use"), (2, "text")]);
        let texts: Vec<&str> = events
            .iter()
            .filter_map(|(_, event)| event["delta"]["text"].as_str())
            .collect();
        assert_eq!(texts, ["first", "second"]);
    }

    #[test]
    fn each_message_has_its_own_id() {
        let mut partial = Partial::new();
        let message = Message {
            role: Role::Assistant,
            content: Vec::new(),
        };
        let (first, _) = partial.finish("m", &message, &Usage::default(), &StopReason::EndTurn);
        let (second, events) =
            partial.finish("m", &message, &Usage::default(), &StopReason::EndTurn);
        assert_ne!(first, second);
        assert_eq!(
            types(&events),
            ["message_start", "message_delta", "message_stop"]
        );
    }
}
