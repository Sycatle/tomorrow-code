//! The message the model is giving, as `stream-json` prints it: the id its `assistant` lines
//! share, and with `--include-partial-messages` the events of the API's stream, rebuilt from what
//! the core gives (the start of the message, the text and thinking deltas as they come, each
//! block once it is complete, then the whole message), as Claude Code prints them in
//! `stream_event` lines.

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
    /// The kind of a block that deltas stream, if it is one.
    fn of(block: &ContentBlock) -> Option<Self> {
        match block {
            ContentBlock::Text { .. } => Some(Self::Text),
            ContentBlock::Thinking { .. } => Some(Self::Thinking),
            _ => None,
        }
    }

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

/// The message being given: the id its lines share, the usage the provider announced when it
/// began, and how many of its blocks are printed already.
pub struct Reply {
    id: String,
    started: Option<Usage>,
    given: usize,
}

impl Reply {
    pub fn new() -> Self {
        Self {
            id: message_id(),
            started: None,
            given: 0,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// The provider began to answer, having read and written `usage` of the cache.
    pub fn start(&mut self, usage: Usage) {
        self.started = Some(usage);
    }

    /// A block is complete and printed: counts it, and gives the usage of its line, the one the
    /// provider announced when it began, as Claude Code prints it.
    pub fn block_done(&mut self) -> Usage {
        self.given += 1;
        self.usage()
    }

    /// The message is over: gives it back with those of its blocks, the whole message, that were
    /// not printed as they completed, and makes way for the next, which has an id of its own.
    pub fn finish<'m>(&mut self, message: &'m Message) -> (Self, &'m [ContentBlock]) {
        let ended = std::mem::replace(self, Self::new());
        let rest = message.content.get(ended.given..).unwrap_or_default();
        (ended, rest)
    }

    /// The usage announced when the message began; zero when the provider announced none.
    fn usage(&self) -> Usage {
        self.started.unwrap_or_default()
    }
}

/// The `stream_event` lines of the message being given: whether `message_start` is out, the open
/// block and the index of the next.
#[derive(Default)]
pub struct Partial {
    started: bool,
    open: Option<Kind>,
    /// The index of the next block.
    next: usize,
    /// What the deltas streamed, one entry per block they opened and that no `BlockDone` ended,
    /// in order.
    streamed: Vec<(Kind, String)>,
}

impl Partial {
    /// `message_start`, once per message, with the usage the provider announced when it began
    /// (zero when it announced none; the final one is in `message_delta`).
    pub fn start(&mut self, model: &str, reply: &Reply) -> Vec<Value> {
        if self.started {
            return Vec::new();
        }
        self.started = true;
        let usage = reply.usage();
        vec![json!({
            "type": "message_start",
            "message": {
                "model": model,
                "id": reply.id(),
                "type": "message",
                "role": "assistant",
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": output::usage_json(&usage),
            },
        })]
    }

    /// The events of a delta: the start of the message and of the block when they are new.
    pub fn delta(&mut self, model: &str, reply: &Reply, kind: Kind, text: &str) -> Vec<Value> {
        let mut events = self.start(model, reply);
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
        events
    }

    /// The events of a block that is complete: the end of the block the deltas opened for it,
    /// with the signature of a thinking block, or the whole block under the next index.
    pub fn block(&mut self, model: &str, reply: &Reply, block: &ContentBlock) -> Vec<Value> {
        let mut events = self.start(model, reply);
        match self.open {
            Some(open) if Kind::of(block) == Some(open) => {
                self.streamed.pop();
                events.extend(closing(self.next - 1, block));
                events.extend(self.close());
            }
            _ => {
                events.extend(self.close());
                events.extend(self.whole(block));
            }
        }
        events
    }

    /// The events that end the message, of which `rest` are the blocks no `BlockDone` gave. They
    /// are taken in order: one the deltas streamed keeps its index; one they did not (tool calls,
    /// server tool results, a text the provider did not stream) is given whole under the next
    /// index, a tool input in one `input_json_delta`. Without `BlockDone`, nothing marks where a
    /// streamed block ends: two texts with only a server tool between them were streamed as one
    /// block, which they stay.
    pub fn finish(
        &mut self,
        model: &str,
        reply: &Reply,
        rest: &[ContentBlock],
        usage: &Usage,
        stop_reason: &StopReason,
    ) -> Vec<Value> {
        let mut events = self.start(model, reply);
        events.extend(self.close());
        let mut streamed = std::mem::take(&mut self.streamed).into_iter().peekable();
        for block in rest {
            // The deltas gave it, alone or with the blocks of its kind that follow.
            if let (Some(kind), Some((open, streamed_text))) =
                (Kind::of(block), streamed.peek_mut())
                && *open == kind
                && let Some(after) = streamed_text.strip_prefix(block_text(block))
            {
                *streamed_text = after.to_owned();
                if streamed_text.is_empty() {
                    streamed.next();
                }
                continue;
            }
            events.extend(self.whole(block));
        }
        events.push(json!({
            "type": "message_delta",
            "delta": { "stop_reason": stop_reason, "stop_sequence": null },
            "usage": output::usage_json(usage),
        }));
        events.push(json!({ "type": "message_stop" }));
        *self = Self::default();
        events
    }

    /// A block no delta gave, under the next index.
    fn whole(&mut self, block: &ContentBlock) -> Vec<Value> {
        let index = self.next;
        self.next += 1;
        let mut events = Vec::with_capacity(4);
        match (Kind::of(block), block) {
            (Some(kind), _) => {
                events.push(json!({
                    "type": "content_block_start",
                    "index": index,
                    "content_block": kind.block(),
                }));
                events.push(json!({
                    "type": "content_block_delta",
                    "index": index,
                    "delta": kind.delta(block_text(block)),
                }));
                events.extend(closing(index, block));
            }
            (None, ContentBlock::ToolUse { id, name, input }) => {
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
            (None, other) => events.push(json!({
                "type": "content_block_start",
                "index": index,
                "content_block": other,
            })),
        }
        events.push(json!({ "type": "content_block_stop", "index": index }));
        events
    }

    fn close(&mut self) -> Option<Value> {
        self.open
            .take()
            .map(|_| json!({ "type": "content_block_stop", "index": self.next - 1 }))
    }
}

/// The text a text or thinking block holds; empty for the others.
fn block_text(block: &ContentBlock) -> &str {
    match block {
        ContentBlock::Text { text, .. } | ContentBlock::Thinking { thinking: text, .. } => text,
        _ => "",
    }
}

/// The deltas that end a block besides its text: the `signature_delta` of a signed thinking
/// block, and one `citations_delta` per source a text cites, which the API sends among the text
/// deltas and which come here once the block is whole.
fn closing(index: usize, block: &ContentBlock) -> impl Iterator<Item = Value> + '_ {
    let delta = move |delta: Value| json!({ "type": "content_block_delta", "index": index, "delta": delta });
    let signature = match block {
        ContentBlock::Thinking { signature, .. } if !signature.is_empty() => Some(delta(
            json!({ "type": "signature_delta", "signature": signature }),
        )),
        _ => None,
    };
    let citations = match block {
        ContentBlock::Text { citations, .. } => Some(citations.iter()),
        _ => None,
    };
    signature.into_iter().chain(
        citations
            .into_iter()
            .flatten()
            .map(move |citation| delta(json!({ "type": "citations_delta", "citation": citation }))),
    )
}

/// An id in the API's shape.
fn message_id() -> String {
    format!("msg_{}", &crate::session::uuid().replace('-', "")[..24])
}

#[cfg(test)]
mod tests {
    use tmrw_provider::Role;

    use super::*;

    fn types(events: &[Value]) -> Vec<&str> {
        events
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect()
    }

    fn message(content: Vec<ContentBlock>) -> Message {
        Message {
            role: Role::Assistant,
            content,
        }
    }

    fn text(text: &str) -> ContentBlock {
        ContentBlock::text(text)
    }

    fn tool_use() -> ContentBlock {
        ContentBlock::ToolUse {
            id: "t1".into(),
            name: "Read".into(),
            input: json!({ "file_path": "a" }),
        }
    }

    #[test]
    fn deltas_open_and_close_their_blocks_and_a_tool_call_comes_whole() {
        let (mut partial, mut reply) = (Partial::default(), Reply::new());
        let mut events = partial.delta("m", &reply, Kind::Thinking, "hm");
        events.extend(partial.delta("m", &reply, Kind::Text, "he"));
        events.extend(partial.delta("m", &reply, Kind::Text, "llo"));
        let message = message(vec![
            ContentBlock::Thinking {
                thinking: "hm".into(),
                signature: "sig".into(),
            },
            text("hello"),
            tool_use(),
        ]);
        let (ended, rest) = reply.finish(&message);
        events.extend(partial.finish("m", &ended, rest, &Usage::default(), &StopReason::ToolUse));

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
        assert_eq!(events[0]["message"]["id"], ended.id());
        assert_eq!(events[8]["index"], 2);
        assert_eq!(events[9]["delta"]["partial_json"], r#"{"file_path":"a"}"#);
        assert_eq!(events[11]["delta"]["stop_reason"], "tool_use");
    }

    #[test]
    fn a_block_the_deltas_did_not_give_takes_the_next_index_in_the_order_of_the_message() {
        let (mut partial, mut reply) = (Partial::default(), Reply::new());
        let mut events = partial.delta("m", &reply, Kind::Text, "first");
        let message = message(vec![text("first"), tool_use(), text("second")]);
        let (ended, rest) = reply.finish(&message);
        events.extend(partial.finish("m", &ended, rest, &Usage::default(), &StopReason::ToolUse));

        let starts: Vec<(u64, &str)> = events
            .iter()
            .filter(|event| event["type"] == "content_block_start")
            .map(|event| {
                (
                    event["index"].as_u64().unwrap(),
                    event["content_block"]["type"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(starts, [(0, "text"), (1, "tool_use"), (2, "text")]);
        let texts: Vec<&str> = events
            .iter()
            .filter_map(|event| event["delta"]["text"].as_str())
            .collect();
        assert_eq!(texts, ["first", "second"]);
    }

    #[test]
    fn the_citations_of_a_text_close_its_block_as_citations_deltas() {
        let (mut partial, reply) = (Partial::default(), Reply::new());
        let citation = json!({ "type": "web_search_result_location", "url": "https://a.test" });
        let cited: ContentBlock = serde_json::from_value(json!({
            "type": "text", "text": "Paris.", "citations": [citation],
        }))
        .unwrap();
        let mut events = partial.delta("m", &reply, Kind::Text, "Paris.");
        events.extend(partial.block("m", &reply, &cited));

        assert_eq!(
            types(&events),
            [
                "message_start",
                "content_block_start",
                "content_block_delta",
                "content_block_delta",
                "content_block_stop",
            ]
        );
        assert_eq!(
            events[3]["delta"],
            json!({ "type": "citations_delta", "citation": citation })
        );
        assert_eq!(events[3]["index"], 0);
    }

    #[test]
    fn complete_blocks_keep_two_texts_a_search_separates_apart_in_the_order_of_the_message() {
        let (mut partial, mut reply) = (Partial::default(), Reply::new());
        reply.start(Usage {
            cache_read_input_tokens: 7,
            ..Usage::default()
        });
        let search = ContentBlock::WebSearchToolResult {
            tool_use_id: "s1".into(),
            content: json!([]),
        };
        let thinking = ContentBlock::Thinking {
            thinking: "hm".into(),
            signature: "sig".into(),
        };
        let mut events = partial.start("m", &reply);
        events.extend(partial.delta("m", &reply, Kind::Thinking, "hm"));
        events.extend(partial.block("m", &reply, &thinking));
        reply.block_done();
        events.extend(partial.delta("m", &reply, Kind::Text, "Searching."));
        events.extend(partial.block("m", &reply, &text("Searching.")));
        reply.block_done();
        events.extend(partial.block("m", &reply, &search));
        reply.block_done();
        events.extend(partial.delta("m", &reply, Kind::Text, "Found."));
        events.extend(partial.block("m", &reply, &text("Found.")));
        reply.block_done();
        let message = message(vec![thinking, text("Searching."), search, text("Found.")]);
        let (ended, rest) = reply.finish(&message);
        assert!(rest.is_empty());
        events.extend(partial.finish("m", &ended, rest, &Usage::default(), &StopReason::EndTurn));

        assert_eq!(events[0]["message"]["usage"]["cache_read_input_tokens"], 7);
        let blocks: Vec<(u64, &str)> = events
            .iter()
            .filter(|event| event["type"] == "content_block_start")
            .map(|event| {
                (
                    event["index"].as_u64().unwrap(),
                    event["content_block"]["type"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            blocks,
            [
                (0, "thinking"),
                (1, "text"),
                (2, "web_search_tool_result"),
                (3, "text")
            ]
        );
        // The signature ends the thinking block, before its stop.
        assert_eq!(events[3]["delta"]["type"], "signature_delta");
        assert_eq!(events[3]["delta"]["signature"], "sig");
        assert_eq!(
            events[4],
            json!({ "type": "content_block_stop", "index": 0 })
        );
        assert_eq!(
            types(&events[events.len() - 2..]),
            ["message_delta", "message_stop"]
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event["type"] == "content_block_stop")
                .count(),
            4
        );
    }

    #[test]
    fn each_message_has_its_own_id() {
        let (mut partial, mut reply) = (Partial::default(), Reply::new());
        let message = message(Vec::new());
        let (first, rest) = reply.finish(&message);
        partial.finish("m", &first, rest, &Usage::default(), &StopReason::EndTurn);
        let (second, rest) = reply.finish(&message);
        let events = partial.finish("m", &second, rest, &Usage::default(), &StopReason::EndTurn);
        assert_ne!(first.id(), second.id());
        assert_eq!(
            types(&events),
            ["message_start", "message_delta", "message_stop"]
        );
    }

    #[test]
    fn the_blocks_printed_as_they_completed_are_not_given_again_by_the_end_of_their_message() {
        let mut reply = Reply::new();
        reply.start(Usage {
            cache_read_input_tokens: 7,
            ..Usage::default()
        });
        let message = message(vec![text("first"), tool_use()]);

        assert_eq!(reply.block_done().cache_read_input_tokens, 7);
        let (_, rest) = reply.finish(&message);
        assert_eq!(rest, &message.content[1..]);
        // The next message counts its own blocks, from none, without the usage of this one.
        let (next, rest) = reply.finish(&message);
        assert_eq!(rest, &message.content[..]);
        assert_eq!(next.usage(), Usage::default());
    }
}
