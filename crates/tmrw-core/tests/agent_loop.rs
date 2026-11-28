use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::json;
use tmrw_core::{AgentConfig, Command, Event, SessionId, spawn};
use tmrw_provider::{
    ContentBlock, Effort, ErrorKind, Message, Provider, ProviderError, Request, Role, StopReason,
    StreamEvent, Usage,
};
use tmrw_tools::ToolRegistry;
use tokio::sync::mpsc;

type Script = Vec<Result<StreamEvent, ProviderError>>;

/// Replays one recorded script per provider call and keeps the requests it received.
struct ScriptedProvider {
    scripts: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<Request>>,
}

impl ScriptedProvider {
    fn new(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            requests: Mutex::default(),
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Provider for ScriptedProvider {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.requests.lock().unwrap().push(request);
        let script = self.scripts.lock().unwrap().pop_front().unwrap_or_else(|| {
            vec![Err(ProviderError {
                kind: ErrorKind::Server,
                message: "script exhausted".into(),
            })]
        });
        futures::stream::iter(script).boxed()
    }
}

fn usage(input: u64, output: u64) -> Usage {
    Usage {
        input_tokens: input,
        output_tokens: output,
        ..Usage::default()
    }
}

fn text_reply(text: &str, input: u64, output: u64) -> Script {
    vec![
        Ok(StreamEvent::TextDelta { text: text.into() }),
        Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: text.into() }],
            },
            usage: usage(input, output),
            stop_reason: StopReason::EndTurn,
        }),
    ]
}

fn tool_reply(id: &str, name: &str, input: serde_json::Value, usage: Usage) -> Script {
    vec![Ok(StreamEvent::MessageDone {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
        },
        usage,
        stop_reason: StopReason::ToolUse,
    })]
}

fn sid() -> SessionId {
    SessionId("s1".into())
}

struct Harness {
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
}

impl Harness {
    fn start(
        provider: Arc<ScriptedProvider>,
        cwd: &std::path::Path,
        allowed_tools: Option<Vec<String>>,
    ) -> Self {
        Self::start_with(provider, cwd, allowed_tools, None)
    }

    fn start_with(
        provider: Arc<ScriptedProvider>,
        cwd: &std::path::Path,
        allowed_tools: Option<Vec<String>>,
        effort: Option<Effort>,
    ) -> Self {
        let (commands, events) = spawn(AgentConfig {
            provider,
            tools: ToolRegistry::core(cwd),
            model: "test-model".into(),
            system: "test system".into(),
            allowed_tools,
            effort,
        });
        Self { commands, events }
    }

    async fn prompt(&self, text: &str) {
        self.commands
            .send(Command::Prompt {
                session_id: sid(),
                text: text.into(),
            })
            .await
            .unwrap();
    }

    async fn next(&mut self) -> Event {
        tokio::time::timeout(Duration::from_secs(10), self.events.recv())
            .await
            .expect("no event within 10 s")
            .expect("event channel closed")
    }

    /// Events up to and including the one that closes the turn.
    async fn turn(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let event = self.next().await;
            let closes = matches!(
                event,
                Event::TurnEnd { .. } | Event::Error { .. } | Event::Interrupted { .. }
            );
            events.push(event);
            if closes {
                return events;
            }
        }
    }
}

#[tokio::test]
async fn text_turn_streams_deltas_then_ends() {
    let provider = ScriptedProvider::new(vec![text_reply("Hello!", 10, 3)]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = Harness::start(provider.clone(), dir.path(), None);

    core.prompt("hi").await;

    assert_eq!(
        core.turn().await,
        [
            Event::TextDelta {
                session_id: sid(),
                text: "Hello!".into()
            },
            Event::TurnEnd {
                session_id: sid(),
                stop_reason: StopReason::EndTurn,
                usage: usage(10, 3)
            },
        ]
    );
    let request = &provider.requests()[0];
    assert_eq!(request.model, "test-model");
    assert_eq!(request.system, "test system");
    assert_eq!(
        request
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["Read", "Grep", "Glob", "Bash"]
    );
}

#[tokio::test]
async fn requests_carry_the_effort_and_one_cache_key_per_session() {
    let provider = ScriptedProvider::new(vec![text_reply("a", 1, 1), text_reply("b", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = Harness::start_with(provider.clone(), dir.path(), None, Some(Effort::High));

    core.prompt("one").await;
    core.turn().await;
    core.prompt("two").await;
    core.turn().await;

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.effort, Some(Effort::High));
        assert_eq!(request.cache_key.as_deref(), Some("s1"));
    }
}

#[tokio::test]
async fn tool_call_runs_and_the_turn_continues_with_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "first\nsecond\n").unwrap();
    let read_input = json!({ "file_path": file });
    let mut first = vec![Ok(StreamEvent::TextDelta {
        text: "Let me read it.".into(),
    })];
    first.extend(tool_reply(
        "toolu_1",
        "Read",
        read_input.clone(),
        usage(100, 20),
    ));
    let provider = ScriptedProvider::new(vec![first, text_reply("It says first.", 150, 8)]);
    let mut core = Harness::start(provider.clone(), dir.path(), None);

    core.prompt("read note.txt").await;

    let result = "     1\tfirst\n     2\tsecond";
    assert_eq!(
        core.turn().await,
        [
            Event::TextDelta {
                session_id: sid(),
                text: "Let me read it.".into()
            },
            Event::ToolCall {
                session_id: sid(),
                id: "toolu_1".into(),
                name: "Read".into(),
                input: read_input
            },
            Event::ToolResult {
                session_id: sid(),
                id: "toolu_1".into(),
                content: result.into(),
                is_error: false
            },
            Event::TextDelta {
                session_id: sid(),
                text: "It says first.".into()
            },
            Event::TurnEnd {
                session_id: sid(),
                stop_reason: StopReason::EndTurn,
                usage: usage(250, 28)
            },
        ]
    );

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let history = &requests[1].messages;
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].role, Role::User);
    assert_eq!(history[1].role, Role::Assistant);
    assert_eq!(
        history[2],
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "toolu_1".into(),
                content: result.into(),
                is_error: false
            }]
        }
    );
}

#[tokio::test]
async fn history_carries_over_between_turns() {
    let provider = ScriptedProvider::new(vec![text_reply("one", 1, 1), text_reply("two", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = Harness::start(provider.clone(), dir.path(), None);

    core.prompt("first").await;
    core.turn().await;
    core.prompt("second").await;
    core.turn().await;

    let second = &provider.requests()[1].messages;
    assert_eq!(second.len(), 3);
    assert_eq!(
        second[2].content,
        [ContentBlock::Text {
            text: "second".into()
        }]
    );
}

#[tokio::test]
async fn tool_outside_allowed_tools_is_refused_without_running() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let command = format!("touch {}", marker.display());
    let provider = ScriptedProvider::new(vec![
        tool_reply(
            "toolu_1",
            "Bash",
            json!({ "command": command }),
            usage(1, 1),
        ),
        tool_reply("toolu_2", "Nope", json!({}), usage(1, 1)),
        text_reply("ok", 1, 1),
    ]);
    let mut core = Harness::start(provider, dir.path(), Some(vec!["Read".into()]));

    core.prompt("run it").await;
    let events = core.turn().await;

    let results = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolResult {
                content, is_error, ..
            } => Some((content.text(), *is_error)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 2);
    assert!(
        results[0].1 && results[0].0.contains("Tool Bash is not allowed"),
        "{results:?}"
    );
    assert!(
        results[1].1 && results[1].0.contains("Tool Nope is not allowed"),
        "{results:?}"
    );
    assert!(!marker.exists());
}

#[tokio::test]
async fn unknown_tool_is_an_error_result_when_everything_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply("toolu_1", "Nope", json!({}), usage(1, 1)),
        text_reply("ok", 1, 1),
    ]);
    let mut core = Harness::start(provider, dir.path(), None);

    core.prompt("go").await;
    let events = core.turn().await;

    assert!(events.iter().any(|event| matches!(
        event,
        Event::ToolResult { content, is_error: true, .. } if content == &"Unknown tool: Nope"
    )));
}

#[tokio::test]
async fn provider_error_becomes_an_error_event() {
    let provider = ScriptedProvider::new(vec![
        vec![Err(ProviderError {
            kind: ErrorKind::RateLimited,
            message: "slow down".into(),
        })],
        text_reply("back", 1, 1),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = Harness::start(provider, dir.path(), None);

    core.prompt("hi").await;
    assert_eq!(
        core.turn().await,
        [Event::Error {
            session_id: sid(),
            kind: ErrorKind::RateLimited,
            message: "slow down".into()
        }]
    );

    core.prompt("again").await;
    assert!(matches!(
        core.turn().await.last(),
        Some(Event::TurnEnd { .. })
    ));
}

#[tokio::test]
async fn interrupt_cancels_the_running_tool_and_keeps_history_valid() {
    let dir = tempfile::tempdir().unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply(
            "toolu_1",
            "Bash",
            json!({ "command": "sleep 60" }),
            usage(5, 5),
        ),
        text_reply("recovered", 1, 1),
    ]);
    let mut core = Harness::start(provider.clone(), dir.path(), None);

    core.commands
        .send(Command::Interrupt { session_id: sid() })
        .await
        .unwrap();
    core.prompt("sleep please").await;
    assert!(matches!(core.next().await, Event::ToolCall { .. }));
    core.commands
        .send(Command::Interrupt { session_id: sid() })
        .await
        .unwrap();

    assert_eq!(core.next().await, Event::Interrupted { session_id: sid() });

    core.prompt("are you there?").await;
    let events = core.turn().await;
    assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));
    let history = &provider.requests()[1].messages;
    assert!(
        history.iter().all(|message| message
            .content
            .iter()
            .all(|block| !matches!(block, ContentBlock::ToolUse { .. }))),
        "{history:?}"
    );
    assert_eq!(history.len(), 2);
}

#[tokio::test]
async fn sessions_run_independently() {
    let provider = ScriptedProvider::new(vec![text_reply("a", 1, 1), text_reply("b", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = Harness::start(provider.clone(), dir.path(), None);

    for id in ["a", "b"] {
        core.commands
            .send(Command::Prompt {
                session_id: SessionId(id.into()),
                text: "hi".into(),
            })
            .await
            .unwrap();
    }
    let mut ended = Vec::new();
    while ended.len() < 2 {
        if let Event::TurnEnd { session_id, .. } = core.next().await {
            ended.push(session_id.0);
        }
    }
    ended.sort();

    assert_eq!(ended, ["a", "b"]);
    assert!(
        provider
            .requests()
            .iter()
            .all(|request| request.messages.len() == 1)
    );
}

#[tokio::test]
async fn resume_starts_the_session_with_the_given_history() {
    let provider = ScriptedProvider::new(vec![text_reply("again", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = Harness::start(provider.clone(), dir.path(), None);
    let history = vec![
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: "one".into() }],
        },
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: "two".into() }],
        },
    ];

    core.commands
        .send(Command::Resume {
            session_id: sid(),
            history: history.clone(),
        })
        .await
        .unwrap();
    core.prompt("three").await;
    core.turn().await;

    let sent = &provider.requests()[0].messages;
    assert_eq!(sent[..2], history);
    assert_eq!(sent.len(), 3);
}
