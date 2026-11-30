//! A fake of what the Responses API does with the reasoning items sent back to it (ADR 0018):
//! after any change of the prefix of a conversation (a tool result shortened, a summary written
//! by the client), the encrypted reasoning that follows the change is dropped, and the model
//! reasons again from nothing. A change that is a compaction item is the one exception: the
//! reasoning after it stays valid. The reasoning of another model goes too (`model_mismatch`,
//! when the model is not a later one of the family), and, for the models before gpt-5.6, the
//! reasoning of the turns before the last message of the user (`turn_boundary`). It reads the
//! bodies of [`OpenAiProvider::api_body`], the bytes the adapter would send.
//!
//! [`CacheServer`] fakes the explicit cache of the same API, as its documentation describes it
//! (developers.openai.com/api/docs/guides/prompt-caching).

use super::*;
use crate::{ToolContent, Transcript};
use std::collections::HashSet;

/// The server side of a conversation: the input and the model it saw last, and what it removed
/// from the input it read last, as the `reason` of an `input_transformations` entry.
#[derive(Default)]
struct Simulator {
    previous: Vec<Value>,
    model: Option<String>,
    removed: Vec<&'static str>,
}

impl Simulator {
    /// The input of `body` as the model gets it: its reasoning items without the ones the change
    /// of prefix, of model or of turn dropped.
    fn read(&mut self, body: &Body) -> Vec<Value> {
        let body: Value = serde_json::from_str(&body.text()).expect("the body is JSON");
        let model = body["model"].as_str().unwrap_or_default().to_owned();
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
        let moved = self
            .model
            .as_deref()
            .is_some_and(|before| before != model && gpt_version(&model) <= gpt_version(before));
        let last_user = input
            .iter()
            .rposition(|item| item["type"] == "message" && item["role"] == "user");
        let turns_apart = !takes_explicit_cache(&model);
        self.removed.clear();
        let mut read = Vec::new();
        for (at, item) in input.iter().enumerate() {
            let reason = if item["type"] != "reasoning" {
                None
            } else if moved {
                Some("model_mismatch")
            } else if turns_apart && last_user.is_some_and(|user| at < user) {
                Some("turn_boundary")
            } else if !by_compaction && changed.is_some_and(|changed| at >= changed) {
                Some("prefix_mismatch")
            } else {
                None
            };
            match reason {
                Some(reason) => self.removed.push(reason),
                None => read.push(item.clone()),
            }
        }
        self.previous = input;
        self.model = Some(model);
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
    body_on("gpt-5.5", messages)
}

fn body_on(model: &str, messages: Vec<crate::SharedMessage>) -> Body {
    let request = Request {
        model: model.into(),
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
fn what_is_removed_is_named_by_its_reason() {
    let mut server = Simulator::default();
    server.read(&body_of(conversation("the whole output of the first call")));
    assert!(server.removed.is_empty());

    server.read(&body_of(conversation("the output, masked")));

    assert_eq!(server.removed, ["prefix_mismatch"]);
}

/// The conversation, then a new message of the user after an answer.
fn next_turn() -> Vec<crate::SharedMessage> {
    let mut all = conversation("first");
    all.push(message(Role::Assistant, vec![text("done")]));
    all.push(message(Role::User, vec![text("and now?")]));
    all
}

#[test]
fn the_reasoning_of_another_model_is_dropped_unless_the_model_is_a_later_one() {
    let mut server = Simulator::default();
    server.read(&body_on("gpt-5.5", conversation("first")));

    let read = server.read(&body_on("gpt-5.4", conversation("first")));

    assert_eq!(reasoning_items(&read), 0);
    assert_eq!(server.removed, ["model_mismatch", "model_mismatch"]);

    let read = server.read(&body_on("gpt-5.6-terra", conversation("first")));

    assert_eq!(reasoning_items(&read), 2, "a later model of the family");
    assert!(server.removed.is_empty());
}

#[test]
fn before_gpt_5_6_the_reasoning_of_the_turns_before_the_last_message_is_dropped() {
    let mut server = Simulator::default();
    server.read(&body_on("gpt-5.5", conversation("first")));

    let read = server.read(&body_on("gpt-5.5", next_turn()));

    assert_eq!(reasoning_items(&read), 0);
    assert_eq!(server.removed, ["turn_boundary", "turn_boundary"]);

    let mut later = Simulator::default();
    later.read(&body_on("gpt-5.6-terra", conversation("first")));

    let read = later.read(&body_on("gpt-5.6-terra", next_turn()));

    assert_eq!(reasoning_items(&read), 2, "the later models keep them");
    assert!(later.removed.is_empty());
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

/// The explicit cache of the API: an entry is the request up to a breakpoint, the breakpoints
/// themselves not being part of it. A request reads at the first 2 and the latest 50 breakpoints
/// it carries, the longest entry it finds there, and writes an entry at each of its breakpoints,
/// up to 4.
#[derive(Default)]
struct CacheServer {
    entries: HashSet<String>,
}

/// What a request did to the cache.
#[derive(Debug, PartialEq)]
struct Served {
    /// The items of the input the cache served.
    read: usize,
    /// The entries the request wrote.
    written: usize,
}

fn unmarked(value: &mut Value) {
    match value {
        Value::Object(entries) => {
            entries.remove("prompt_cache_breakpoint");
            entries.values_mut().for_each(unmarked);
        }
        Value::Array(items) => items.iter_mut().for_each(unmarked),
        _ => {}
    }
}

/// The items of the input of `body`, breakpoints left out.
fn input_of(body: &Body) -> Vec<Value> {
    let body: Value = serde_json::from_str(&body.text()).expect("the body is JSON");
    let mut input = body["input"].as_array().cloned().unwrap_or_default();
    input.iter_mut().for_each(unmarked);
    input
}

impl CacheServer {
    fn serve(&mut self, body: &Body) -> Served {
        let sent = serde_json::from_str(&body.text()).expect("the body is JSON");
        self.serve_json(&sent)
    }

    fn serve_json(&mut self, sent: &Value) -> Served {
        let mut input = sent["input"].as_array().cloned().unwrap_or_default();
        let marked: Vec<usize> = (0..input.len())
            .filter(|&at| input[at].to_string().contains("prompt_cache_breakpoint"))
            .collect();
        input.iter_mut().for_each(unmarked);
        let entry = |at: usize| {
            json!([
                sent["model"],
                sent["tools"],
                sent["instructions"],
                &input[..=at]
            ])
            .to_string()
        };
        let read = marked
            .iter()
            .take(2)
            .chain(marked.iter().skip(marked.len().saturating_sub(50)))
            .filter(|&&at| self.entries.contains(&entry(at)))
            .map(|&at| at + 1)
            .max()
            .unwrap_or(0);
        let written = marked
            .iter()
            .take(4)
            .filter(|&&at| self.entries.insert(entry(at)))
            .count();
        Served { read, written }
    }
}

fn explicit_body(messages: Vec<crate::SharedMessage>) -> Body {
    let provider = OpenAiProvider::with_config(OpenAiConfig {
        explicit_cache: Some(ExplicitCache {
            ttl: CacheTtl::Standard,
        }),
        ..OpenAiConfig::default()
    });
    let request = Request {
        model: "gpt-5.6-terra".into(),
        system: "Be brief.".into(),
        messages: Transcript::from(messages),
        ..Request::default()
    };
    provider.api_body(&request)
}

#[test]
fn a_request_reads_what_the_one_before_it_wrote() {
    let mut server = CacheServer::default();
    let mut all = conversation("first");
    all.push(message(Role::Assistant, vec![text("done")]));
    all.push(message(Role::User, vec![text("and now?")]));

    // Items of the input: the developer message, then 1 for a user message, 2 for an answer
    // (reasoning and call), 1 for a result.
    let first = server.serve(&explicit_body(all[..1].to_vec()));
    let second = server.serve(&explicit_body(all[..3].to_vec()));
    let third = server.serve(&explicit_body(all[..5].to_vec()));
    let fourth = server.serve(&explicit_body(all.clone()));

    assert_eq!(
        first,
        Served {
            read: 0,
            written: 2
        }
    );
    assert_eq!(
        second,
        Served {
            read: 2,
            written: 1
        }
    );
    assert_eq!(
        third,
        Served {
            read: 5,
            written: 1
        }
    );
    assert_eq!(
        fourth,
        Served {
            read: 8,
            written: 1
        },
        "the whole of the third request, whatever lies after it"
    );
}

#[test]
fn a_request_with_only_its_own_end_marked_reads_nothing() {
    // What the adapter did before: the end of the request was its only breakpoint.
    let only_the_end = |messages: &[crate::SharedMessage]| {
        let mut sent: Value =
            serde_json::from_str(&explicit_body(messages.to_vec()).text()).unwrap();
        let input = sent["input"].as_array_mut().unwrap();
        input.iter_mut().for_each(unmarked);
        assert!(mark(input.last_mut().unwrap()));
        sent
    };
    let mut server = CacheServer::default();
    let all = conversation("first");

    let first = server.serve_json(&only_the_end(&all[..3]));
    let second = server.serve_json(&only_the_end(&all[..5]));

    assert_eq!(
        first,
        Served {
            read: 0,
            written: 1
        }
    );
    assert_eq!(
        second,
        Served {
            read: 0,
            written: 1
        },
        "the end of the request before is not a lookup point of this one"
    );
}

#[test]
fn the_bytes_a_request_sent_are_the_ones_the_next_one_sends_again() {
    let all = conversation("first");

    let before = input_of(&explicit_body(all[..3].to_vec()));
    let after = input_of(&explicit_body(all.clone()));

    assert_eq!(
        after[..before.len()],
        before[..],
        "only breakpoints were added or taken away"
    );
}
