//! A tool result is bounded where it enters the conversation (ADR 0018): over its budget, the
//! model gets a preview and a reference, the journal keeps the full output, and `Read` and `Grep`
//! read it back. The message the journal holds is the bounded one, so a resume replays it as it was.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tmrw_core::{
    AgentConfig, Command, ContextEdit, Core, Event, Journal, JournaledMessage, ResumedHistory,
    SessionId, ToolOutputBudget,
};
use tmrw_provider::{
    AccountSwitch, CacheTurn, Capabilities, ContentBlock, Message, Provider, ProviderError,
    Request, Role, SharedMessage, StopReason, StreamEvent, ToolContent, ToolSpec, Usage,
};
use tmrw_tools::{FileState, Grep, Read, Tool, ToolRegistry};
use tokio::sync::mpsc;

/// 2 000 tokens, the floor of a budget.
const LIMIT: usize = 8_000;

/// The full output of `Big`: many lines, some of them with multi-byte characters.
fn big() -> String {
    (0..6_000)
        .map(|n| format!("row {n:05} é日本{}\n", "·".repeat(n % 7)))
        .collect()
}

struct Big;

impl Tool for Big {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Big".into(),
            description: String::new(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn call(&self, _: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Ok(big()) })
    }
}

/// Calls `Big`, then `Read` on the reference its result carries, then `Grep` on it, then answers.
struct Script {
    requests: Mutex<Vec<Vec<String>>>,
}

impl Script {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::default(),
        })
    }

    fn requests(&self) -> Vec<Vec<String>> {
        self.requests.lock().unwrap().clone()
    }
}

/// The `output:<id>` the latest cut result of a request names, if any.
fn reference(request: &Request) -> Option<String> {
    let messages = request.messages.messages();
    let json = messages
        .iter()
        .rev()
        .map(|message| message.content_json())
        .find(|json| json.contains("kept as output:"))?;
    let at = json.find("kept as output:")? + "kept as ".len();
    let end = json[at..].find(':')? + at + 1;
    let digits = json[end..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    Some(format!("output:{digits}"))
}

impl Provider for Script {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let sent = request
            .messages
            .messages()
            .iter()
            .map(|message| message.content_json().to_owned())
            .collect::<Vec<_>>();
        let n = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(sent);
            requests.len()
        };
        let last = request.messages.last().unwrap().content_json().to_owned();
        let call = |name: &str, input: Value| {
            (
                ContentBlock::ToolUse {
                    id: format!("toolu_{n}"),
                    name: name.into(),
                    input,
                },
                StopReason::ToolUse,
            )
        };
        let (block, stop_reason) = match (n, reference(&request)) {
            (1, _) => call("Big", json!({})),
            (2, Some(id)) => call("Read", json!({ "file_path": id, "offset": 3, "limit": 4 })),
            (3, Some(id)) => call(
                "Grep",
                json!({ "pattern": "^row 0004[0-1]", "path": id, "output_mode": "content" }),
            ),
            _ if last.contains("tool_result") && n < 4 => call("Big", json!({})),
            _ => (
                ContentBlock::Text {
                    text: format!("answer {n}"),
                },
                StopReason::EndTurn,
            ),
        };
        futures::stream::iter([Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: vec![block],
            },
            usage: Usage::default(),
            stop_reason,
        })])
        .boxed()
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities::default()
    }
}

/// A journal that keeps the outputs and the messages, as the store does.
#[derive(Default)]
struct Kept {
    messages: Mutex<Vec<SharedMessage>>,
    outputs: Mutex<Vec<(String, String)>>,
}

impl Kept {
    fn rows(&self) -> Vec<JournaledMessage> {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .map(|message| JournaledMessage {
                role: message.role(),
                json: message.content_json().to_owned(),
            })
            .collect()
    }

    fn outputs(&self) -> Vec<String> {
        self.outputs
            .lock()
            .unwrap()
            .iter()
            .map(|(_, content)| content.clone())
            .collect()
    }
}

impl Journal for Kept {
    fn append(&self, _: &SessionId, message: &SharedMessage) -> BoxFuture<'static, ()> {
        self.messages.lock().unwrap().push(message.clone());
        Box::pin(async {})
    }

    fn open_child(&self, _: &SessionId, _: &SessionId) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn account_switch(&self, _: &SessionId, _: &AccountSwitch) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn edit(&self, _: &SessionId, _: &ContextEdit) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn cache_turn(&self, _: &SessionId, _: &CacheTurn) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn store_output(
        &self,
        session: &SessionId,
        content: String,
    ) -> BoxFuture<'static, Option<u64>> {
        let mut outputs = self.outputs.lock().unwrap();
        outputs.push((session.0.clone(), content));
        let id = outputs.len() as u64;
        Box::pin(async move { Some(id) })
    }

    fn read_output(
        &self,
        session: &SessionId,
        id: u64,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        let found = self
            .outputs
            .lock()
            .unwrap()
            .get(usize::try_from(id).unwrap() - 1)
            .filter(|(owner, _)| *owner == session.0)
            .map(|(_, content)| content.clone());
        Box::pin(async move { Ok(found) })
    }
}

fn core(provider: Arc<Script>, journal: Option<Arc<Kept>>, budget: ToolOutputBudget) -> Core {
    Core::new(AgentConfig {
        provider,
        tools: Arc::new(|| {
            let mut tools = ToolRegistry::new();
            tools.register(Big);
            tools.register(Read::new(FileState::default()));
            tools.register(Grep::new(std::env::temp_dir()));
            tools
        }),
        model: "test-model".into(),
        system: "test system".into(),
        context: None,
        allowed_tools: None,
        effort: None,
        journal: journal.map(|journal| journal as Arc<dyn Journal>),
        max_turns: None,
    })
    .with_tool_output(budget)
}

fn budget() -> ToolOutputBudget {
    ToolOutputBudget::new(Some(2_000), Some(1_000), BTreeMap::new())
}

async fn turn(
    core: &Core,
    history: ResumedHistory,
    prompt: &str,
) -> (Vec<Event>, mpsc::Sender<Command>) {
    let (commands, mut events) = core.open(SessionId("s".into()), history);
    commands
        .send(Command::Prompt {
            text: prompt.into(),
            images: Vec::new(),
        })
        .await
        .unwrap();
    let mut seen = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("no event within 10 s")
            .expect("event channel closed");
        let closes = matches!(event, Event::TurnEnd { .. } | Event::Error { .. });
        seen.push(event);
        if closes {
            return (seen, commands);
        }
    }
}

fn results(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::ToolResult { content, .. } => Some(content.text()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_result_over_its_budget_is_a_preview_and_the_journal_keeps_the_whole() {
    let provider = Script::new();
    let journal = Arc::new(Kept::default());
    let core = core(provider.clone(), Some(journal.clone()), budget());
    let (events, _commands) = turn(&core, ResumedHistory::default(), "go").await;
    assert!(
        matches!(events.last(), Some(Event::TurnEnd { .. })),
        "{events:?}"
    );

    // Whatever the tool printed, nothing over the budget was sent, shown or journaled.
    for request in provider.requests() {
        for message in &request {
            if message.contains("tool_result") {
                assert!(message.len() < LIMIT * 2, "{} bytes", message.len());
            }
        }
    }
    for text in results(&events) {
        assert!(text.len() <= LIMIT, "{} bytes shown", text.len());
    }
    assert_eq!(journal.outputs(), [big()], "the output, byte for byte");

    let results = results(&events);
    assert!(results[0].contains("output:1"), "{}", results[0]);
    assert!(results[0].starts_with("row 00000 é日本\n"), "the head");
    assert!(results[0].contains("row 05999 é日本\n"), "the tail");
    // `Read` of the reference: the lines asked for, as they were written.
    let expected = big()
        .split_inclusive('\n')
        .skip(2)
        .take(4)
        .collect::<String>();
    assert!(results[1].starts_with(&expected), "{}", results[1]);
    // `Grep` of the reference.
    assert_eq!(
        results[2].trim_end(),
        "output:1:41:row 00040 é日本·····\noutput:1:42:row 00041 é日本······"
    );
}

#[tokio::test]
async fn the_context_report_counts_the_outputs_that_were_cut() {
    let journal = Arc::new(Kept::default());
    let core = core(Script::new(), Some(journal), budget());
    let (commands, mut events) = core.open(SessionId("s".into()), ResumedHistory::default());
    let mut shown = None;
    let mut report = None;
    commands
        .send(Command::Prompt {
            text: "go".into(),
            images: Vec::new(),
        })
        .await
        .unwrap();
    while report.is_none() {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("no event within 10 s")
            .expect("event channel closed");
        match event {
            Event::ToolResult { content, .. } if shown.is_none() => shown = Some(content.text()),
            Event::TurnEnd { .. } => commands.send(Command::Context).await.unwrap(),
            Event::Context { report: found, .. } => report = Some(found),
            _ => {}
        }
    }

    let bounded = report.unwrap().bounded;
    assert_eq!(bounded.count, 1, "`Big` was cut once, the reads were not");
    let kept_out = big().len() - shown.unwrap().len();
    assert_eq!(bounded.saved_tokens, kept_out as u64 / 4);
}

#[tokio::test]
async fn the_journaled_message_is_the_bounded_one_and_a_resume_replays_its_bytes() {
    let provider = Script::new();
    let journal = Arc::new(Kept::default());
    let core = core(provider.clone(), Some(journal.clone()), budget());
    let (_, commands) = turn(&core, ResumedHistory::default(), "go").await;
    drop(commands);
    let before = provider.requests().last().unwrap().clone();

    // The journal holds, for the result of `Big`, what the model was sent.
    let rows = journal.rows();
    let journaled = rows
        .iter()
        .find(|row| row.role == Role::User && row.json.contains("kept as output:1"))
        .expect("the bounded result is journaled");
    assert!(
        journaled.json.len() < LIMIT * 2,
        "{} bytes",
        journaled.json.len()
    );
    assert!(
        !journaled.json.contains("row 03000"),
        "the middle is not in the message"
    );

    // A session resumed from the journal sends the same bytes, and reads the output back.
    let history = ResumedHistory::replay(&SessionId("s".into()), rows, Vec::new()).unwrap();
    let resumed = Script::new();
    let core = self::core(resumed.clone(), Some(journal.clone()), budget());
    let (events, _commands) = turn(&core, history, "again").await;
    assert!(
        matches!(events.last(), Some(Event::TurnEnd { .. })),
        "{events:?}"
    );
    let first = &resumed.requests()[0];
    assert_eq!(first[..before.len()], before[..], "the resume is exact");
    assert_eq!(journal.outputs().len(), 2, "the resumed turn kept its own");
}

#[tokio::test]
async fn a_session_without_a_journal_is_cut_all_the_same_and_says_the_rest_is_gone() {
    let provider = Script::new();
    let core = core(provider.clone(), None, budget());
    let (events, _commands) = turn(&core, ResumedHistory::default(), "go").await;
    let results = results(&events);
    assert!(results[0].len() <= LIMIT, "{} bytes", results[0].len());
    assert!(results[0].contains("not kept"), "{}", results[0]);
    assert!(!results[0].contains("output:"), "{}", results[0]);
}

#[tokio::test]
async fn a_result_within_its_budget_is_not_kept() {
    let provider = Script::new();
    let journal = Arc::new(Kept::default());
    let roomy = ToolOutputBudget::new(Some(100_000), None, BTreeMap::new());
    let core = core(provider, Some(journal.clone()), roomy);
    let (events, _commands) = turn(&core, ResumedHistory::default(), "go").await;
    let results = results(&events);
    assert_eq!(results[0], big());
    assert!(journal.outputs().is_empty());
    let sent: ToolContent = results[0].clone().into();
    assert_eq!(sent.text().len(), big().len());
}
