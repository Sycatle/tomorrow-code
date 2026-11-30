//! Synthetic conversations and requests, deterministic so two runs measure the same bytes.
//!
//! A *turn* is one user prompt answered with one tool call and a closing text: four messages
//! (user text, assistant text + `tool_use`, user `tool_result`, assistant text). Tool outputs
//! have realistic sizes (see [`tool_output_len`]), about 3 KB per turn on average, which is what
//! an agent reading files and running commands produces.

use serde_json::json;
use tmrw_provider::{Compaction, ContentBlock, Message, Request, Role, SharedMessage};
use tmrw_tools::ToolRegistry;

/// A xorshift generator: the bench must not depend on `rand` and must replay identically.
pub struct Rng(u64);

impl Rng {
    /// Starts the sequence at `seed` (never zero).
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    /// The next value in `0..bound`.
    pub fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % bound
    }
}

const WORDS: [&str; 32] = [
    "session",
    "provider",
    "request",
    "journal",
    "context",
    "cache",
    "prefix",
    "stream",
    "token",
    "tool",
    "result",
    "history",
    "message",
    "agent",
    "sandbox",
    "policy",
    "permission",
    "config",
    "module",
    "function",
    "struct",
    "error",
    "handler",
    "buffer",
    "channel",
    "runtime",
    "task",
    "event",
    "schema",
    "index",
    "query",
    "writer",
];

/// `len` bytes of words, lines of about 80 columns, like source or command output.
pub fn text(rng: &mut Rng, len: usize) -> String {
    let mut out = String::with_capacity(len + 16);
    let mut column = 0;
    while out.len() < len {
        let word = WORDS[rng.below(WORDS.len() as u64) as usize];
        if column + word.len() > 80 {
            out.push('\n');
            column = 0;
        } else if column > 0 {
            out.push(' ');
            column += 1;
        }
        out.push_str(word);
        column += word.len();
    }
    out.truncate(len);
    out
}

/// Size of one tool output: mostly short, sometimes a screenful, rarely a capped file read
/// (outputs are capped at 30,000 characters by the tools).
fn tool_output_len(rng: &mut Rng) -> usize {
    let (base, spread) = match rng.below(100) {
        0..40 => (300, 200),
        40..75 => (1_500, 1_000),
        75..95 => (6_000, 4_000),
        _ => (20_000, 8_000),
    };
    base + rng.below(spread) as usize
}

/// `turns` turns of conversation, four messages each.
pub fn history(turns: usize, seed: u64) -> Vec<Message> {
    let mut rng = Rng::new(seed);
    let mut messages = Vec::with_capacity(turns * 4);
    for turn in 0..turns {
        let id = format!("toolu_{turn:08}");
        let (name, input) = match rng.below(4) {
            0 => (
                "Read",
                json!({ "file_path": format!("/home/dev/project/src/{}.rs", text(&mut rng, 12).replace([' ', '\n'], "_")) }),
            ),
            1 => (
                "Grep",
                json!({ "pattern": text(&mut rng, 14), "path": "/home/dev/project", "output_mode": "content" }),
            ),
            2 => (
                "Bash",
                json!({ "command": format!("cargo test -p {}", text(&mut rng, 10).replace([' ', '\n'], "-")), "description": "Run the tests" }),
            ),
            _ => (
                "Edit",
                json!({ "file_path": "/home/dev/project/src/lib.rs", "old_string": text(&mut rng, 160), "new_string": text(&mut rng, 200) }),
            ),
        };
        let prompt_len = 80 + rng.below(160) as usize;
        let output_len = tool_output_len(&mut rng);
        let reply_len = 250 + rng.below(450) as usize;
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: text(&mut rng, prompt_len),
            }],
        });
        messages.push(Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text {
                    text: text(&mut rng, 120),
                },
                ContentBlock::ToolUse {
                    id: id.clone(),
                    name: name.into(),
                    input,
                },
            ],
        });
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: text(&mut rng, output_len).into(),
                is_error: false,
            }],
        });
        messages.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: text(&mut rng, reply_len),
            }],
        });
    }
    messages
}

/// A request as the core builds it: the real tool set, a project-sized system prompt and the
/// whole history.
pub fn request(turns: usize) -> Request {
    Request {
        model: "claude-sonnet-4-5".into(),
        system: text(&mut Rng::new(7), 8_000).into(),
        messages: history(turns, 42).iter().map(SharedMessage::new).collect(),
        tools: ToolRegistry::core(".").specs().into(),
        max_tokens: 32_000,
        effort: None,
        cache_key: Some("session-0".into()),
        frozen_head: false,
        compaction: Compaction::Off,
        prewarm: false,
        clearing: Default::default(),
        long_turn: false,
    }
}

/// [`request`] for a session whose first message is the frozen context of the project, the form
/// every session of the CLI takes: the Anthropic adapter puts a 1 h breakpoint on it.
pub fn frozen_request(turns: usize) -> Request {
    Request {
        frozen_head: true,
        ..request(turns)
    }
}

/// A complete Anthropic SSE stream of one assistant message: thinking, about 150 text deltas
/// and a `tool_use` whose input arrives as partial JSON, the shape of a real answer.
pub fn sse_stream() -> Vec<u8> {
    let mut rng = Rng::new(11);
    let mut out = String::new();
    let mut event = |name: &str, data: serde_json::Value| {
        out.push_str(&format!("event: {name}\ndata: {data}\n\n"));
    };
    event(
        "message_start",
        json!({ "type": "message_start", "message": { "id": "msg_bench", "type": "message", "role": "assistant", "model": "claude-sonnet-4-5", "content": [], "stop_reason": null, "usage": { "input_tokens": 25, "cache_read_input_tokens": 4000, "output_tokens": 1 } } }),
    );
    event(
        "content_block_start",
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
    );
    for _ in 0..150 {
        event("ping", json!({ "type": "ping" }));
        event(
            "content_block_delta",
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": text(&mut rng, 24) } }),
        );
    }
    event(
        "content_block_stop",
        json!({ "type": "content_block_stop", "index": 0 }),
    );
    event(
        "content_block_start",
        json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "tool_use", "id": "toolu_bench", "name": "Edit", "input": {} } }),
    );
    for piece in [
        "{\"file_path\":\"/home/dev/project/src/lib.rs\",",
        "\"old_string\":\"let value = 1;\",",
        "\"new_string\":\"let value = 2;\"}",
    ] {
        event(
            "content_block_delta",
            json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": piece } }),
        );
    }
    event(
        "content_block_stop",
        json!({ "type": "content_block_stop", "index": 1 }),
    );
    event(
        "message_delta",
        json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" }, "usage": { "output_tokens": 420 } }),
    );
    event("message_stop", json!({ "type": "message_stop" }));
    out.into_bytes()
}

/// The size of a message as the API would receive it, to report how much a history weighs.
pub fn wire_len(messages: &[Message]) -> usize {
    serde_json::to_string(messages).map_or(0, |json| json.len())
}
