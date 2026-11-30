//! A fake of what the Responses API does with the reasoning items sent back to it (ADR 0018):
//! after any change of the prefix of a conversation (a tool result shortened, a summary written
//! by the client), the encrypted reasoning that follows the change is dropped, and the model
//! reasons again from nothing. A change that is a compaction item is the one exception: the
//! reasoning after it stays valid. It reads the bodies of [`OpenAiProvider::api_body`], the
//! bytes the adapter would send.

use super::*;
use crate::{ToolContent, Transcript};

/// The server side of a conversation: the input it saw last.
#[derive(Default)]
struct Simulator {
    previous: Vec<Value>,
}

impl Simulator {
    /// The input of `body` as the model gets it: its reasoning items without the ones the change
    /// of prefix dropped.
    fn read(&mut self, body: &Body) -> Vec<Value> {
        let body: Value = serde_json::from_str(&body.text()).expect("the body is JSON");
        let input = body["input"].as_array().cloned().unwrap_or_default();
        let changed = self
            .previous
            .iter()
            .zip(&input)
            .position(|(before, now)| before != now)
            .or((input.len() < self.previous.len()).then_some(input.len()));
        let by_compaction = changed
            .and_then(|at| input.get(at))
            .is_some_and(|item| item["type"] == "compaction");
        let read = input
            .iter()
            .enumerate()
            .filter(|(at, item)| {
                let dropped = item["type"] == "reasoning"
                    && !by_compaction
                    && changed.is_some_and(|changed| *at >= changed);
                !dropped
            })
            .map(|(_, item)| item.clone())
            .collect();
        self.previous = input;
        read
    }
}

fn reasoning(id: &str) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: String::new(),
        signature: format!(
            "{REASONING_PREFIX}{}",
            json!({ "type": "reasoning", "summary": [], "encrypted_content": id })
        ),
    }
}

fn message(role: Role, content: Vec<ContentBlock>) -> crate::SharedMessage {
    Message { role, content }.into()
}

fn text(text: &str) -> ContentBlock {
    ContentBlock::Text { text: text.into() }
}

fn call(id: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: "read".into(),
        input: json!({}),
    }
}

fn result(id: &str, output: &str) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: id.into(),
        content: ToolContent::Text(output.into()),
        is_error: false,
    }
}

/// A conversation of two tool turns, each one with its reasoning; `first_output` is what the
/// first call returned.
fn conversation(first_output: &str) -> Vec<crate::SharedMessage> {
    vec![
        message(Role::User, vec![text("fix it")]),
        message(Role::Assistant, vec![reasoning("r1"), call("c1")]),
        message(Role::User, vec![result("c1", first_output)]),
        message(Role::Assistant, vec![reasoning("r2"), call("c2")]),
        message(Role::User, vec![result("c2", "second")]),
    ]
}

fn body_of(messages: Vec<crate::SharedMessage>) -> Body {
    let request = Request {
        model: "gpt-5.5".into(),
        system: "Be brief.".into(),
        messages: Transcript::from(messages),
        ..Request::default()
    };
    OpenAiProvider::new().api_body(&request)
}

fn reasoning_items(items: &[Value]) -> usize {
    items
        .iter()
        .filter(|item| item["type"] == "reasoning")
        .count()
}

#[test]
fn a_conversation_that_only_grows_keeps_its_reasoning() {
    let mut server = Simulator::default();
    let all = conversation("first");

    server.read(&body_of(all[..3].to_vec()));
    let read = server.read(&body_of(all));

    assert_eq!(reasoning_items(&read), 2);
}

#[test]
fn a_shortened_result_drops_the_reasoning_that_follows_it() {
    let mut server = Simulator::default();
    server.read(&body_of(conversation("the whole output of the first call")));

    let read = server.read(&body_of(conversation("the output, masked")));

    assert_eq!(
        reasoning_items(&read),
        1,
        "the first reasoning precedes the change, the second follows it"
    );
}

#[test]
fn a_summary_written_by_the_client_drops_the_reasoning() {
    let mut server = Simulator::default();
    server.read(&body_of(conversation("first")));
    let mut summarized = vec![message(
        Role::User,
        vec![text("summary of the work so far")],
    )];
    summarized.extend(conversation("first").split_off(3));

    let read = server.read(&body_of(summarized));

    assert_eq!(reasoning_items(&read), 0);
}

#[test]
fn a_compaction_item_keeps_the_reasoning_that_follows_it() {
    let mut server = Simulator::default();
    server.read(&body_of(conversation("first")));
    let kept = compaction_block(&json!({ "type": "compaction", "encrypted_content": "opaque" }));
    let mut compacted = vec![message(Role::User, vec![kept])];
    compacted.extend(conversation("first").split_off(3));

    let read = server.read(&body_of(compacted));

    assert_eq!(
        read[0]["type"], "compaction",
        "sent back as the API wrote it"
    );
    assert_eq!(read[0]["encrypted_content"], "opaque");
    assert_eq!(reasoning_items(&read), 1);
}
