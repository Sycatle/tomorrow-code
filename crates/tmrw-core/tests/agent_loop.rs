use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tmrw_core::{
    AgentConfig, Command, Core, Delivery, Event, INTERRUPTED, Interruption, Journal,
    JournaledMessage, MAX_TURNS, QueuedPrompt, ResumedHistory, SessionId,
};
use tmrw_provider::{
    AccountSwitch, CacheMiss, CacheMode, CacheTurn, Capabilities, ContentBlock, Effort, ErrorKind,
    ImageSource, Message, Provider, ProviderError, Request, Role, SharedMessage, StopReason,
    StreamEvent, ToolSpec, Usage,
};
use tmrw_tools::{
    Answer, BashEditDiff, Question, Reported, ReportedCall, SecurityEvent, Tool, ToolRegistry,
    ask_user,
};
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

/// The messages of a request, parsed.
fn sent(request: &Request) -> Vec<Message> {
    request
        .messages
        .iter()
        .map(SharedMessage::message)
        .collect()
}

/// `message` as the journal holds it.
fn row(message: &Message) -> JournaledMessage {
    JournaledMessage {
        role: message.role,
        json: SharedMessage::new(message).content_json().to_owned(),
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
                content: vec![ContentBlock::text(text)],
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

fn config(provider: Arc<dyn Provider>, cwd: &std::path::Path) -> AgentConfig {
    let cwd = cwd.to_path_buf();
    AgentConfig {
        provider,
        tools: Arc::new(move || ToolRegistry::core(&cwd)),
        model: "test-model".into(),
        system: "test system".into(),
        context: None,
        allowed_tools: None,
        effort: None,
        journal: None,
        max_turns: None,
    }
}

/// Keeps what the core journals, in order.
#[derive(Default)]
struct MemoryJournal {
    messages: Mutex<Vec<(SessionId, SharedMessage)>>,
    cache_turns: Mutex<Vec<CacheTurn>>,
}

impl MemoryJournal {
    fn cache_turns(&self) -> Vec<CacheTurn> {
        self.cache_turns.lock().unwrap().clone()
    }

    fn of(&self, session: &SessionId) -> Vec<Message> {
        self.bytes_of(session)
            .iter()
            .map(SharedMessage::message)
            .collect()
    }

    /// The messages as the core handed them over, bytes included.
    fn bytes_of(&self, session: &SessionId) -> Vec<SharedMessage> {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id == session)
            .map(|(_, message)| message.clone())
            .collect()
    }
}

impl Journal for MemoryJournal {
    fn append(&self, session: &SessionId, message: &SharedMessage) -> BoxFuture<'static, ()> {
        self.messages
            .lock()
            .unwrap()
            .push((session.clone(), message.clone()));
        Box::pin(async {})
    }

    fn open_child(&self, _: &SessionId, _: &SessionId) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn account_switch(&self, _: &SessionId, _: &AccountSwitch) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn edit(&self, _: &SessionId, _: &tmrw_core::ContextEdit) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn cache_turn(&self, _: &SessionId, turn: &CacheTurn) -> BoxFuture<'static, ()> {
        self.cache_turns.lock().unwrap().push(*turn);
        Box::pin(async {})
    }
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
        Self::open(AgentConfig {
            allowed_tools,
            ..config(provider, cwd)
        })
    }

    fn open(config: AgentConfig) -> Self {
        Self::resume(&Core::new(config), sid(), Vec::new())
    }

    fn resume(core: &Core, id: SessionId, history: Vec<Message>) -> Self {
        let rows = history.iter().map(row).collect();
        let history = ResumedHistory::replay(&id, rows, Vec::new()).expect("a readable journal");
        let (commands, events) = core.open(id, history);
        Self { commands, events }
    }

    async fn prompt(&self, text: &str) {
        self.commands
            .send(Command::Prompt {
                text: text.into(),
                images: Vec::new(),
            })
            .await
            .unwrap();
    }

    async fn prompt_with(&self, text: &str, images: Vec<ImageSource>) {
        self.commands
            .send(Command::Prompt {
                text: text.into(),
                images,
            })
            .await
            .unwrap();
    }

    async fn interrupt(&self) {
        self.commands.send(Command::Interrupt).await.unwrap();
    }

    /// The next event, assistant messages skipped.
    async fn next(&mut self) -> Event {
        loop {
            let event = self.next_raw().await;
            if !matches!(event, Event::AssistantMessage { .. }) {
                return event;
            }
        }
    }

    /// The next event, cache turns and the start of a turn skipped.
    async fn next_raw(&mut self) -> Event {
        loop {
            let event = self.next_any().await;
            if !matches!(event, Event::CacheTurn { .. } | Event::TurnStarted { .. }) {
                return event;
            }
        }
    }

    async fn next_any(&mut self) -> Event {
        tokio::time::timeout(Duration::from_secs(10), self.events.recv())
            .await
            .expect("no event within 10 s")
            .expect("event channel closed")
    }

    /// Events up to and including the one that closes the turn, assistant messages skipped.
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
async fn a_turn_starts_with_its_time() {
    let provider = ScriptedProvider::new(vec![text_reply("Hello!", 10, 3)]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = Harness::start(provider, dir.path(), None);

    core.prompt("hi").await;

    let Event::TurnStarted { at, .. } = core.next_any().await else {
        panic!("the turn starts first");
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(now.abs_diff(at) < 60, "{at} is now");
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
    assert_eq!(&*request.system, "test system");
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
async fn each_session_announces_the_tools_of_its_own_registry() {
    let provider = ScriptedProvider::new(vec![text_reply("a", 1, 1), text_reply("b", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_path_buf();
    let opened = Arc::new(Mutex::new(0));
    let core = Core::new(AgentConfig {
        tools: Arc::new(move || {
            let mut tools = ToolRegistry::core(&cwd);
            let mut opened = opened.lock().unwrap();
            if *opened > 0 {
                tools.retain(|name| name != "Grep");
            }
            *opened += 1;
            tools
        }),
        ..config(provider.clone(), dir.path())
    });

    let mut first = Harness::resume(&core, SessionId("first".into()), Vec::new());
    let mut second = Harness::resume(&core, SessionId("second".into()), Vec::new());
    first.prompt("one").await;
    first.turn().await;
    second.prompt("two").await;
    second.turn().await;

    let names = |request: &Request| {
        request
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<Vec<_>>()
    };
    let requests = provider.requests();
    assert_eq!(names(&requests[0]), ["Read", "Grep", "Glob", "Bash"]);
    assert_eq!(names(&requests[1]), ["Read", "Glob", "Bash"]);
}

#[tokio::test]
async fn requests_carry_the_effort_and_one_cache_key_per_session() {
    let provider = ScriptedProvider::new(vec![text_reply("a", 1, 1), text_reply("b", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = Harness::open(AgentConfig {
        effort: Some(Effort::High),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("one").await;
    core.turn().await;
    core.prompt("two").await;
    core.turn().await;

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request.effort, Some(Effort::High));
    }
    assert!(
        requests[0]
            .cache_key
            .as_deref()
            .is_some_and(|key| key.starts_with("tmrw-"))
    );
    assert_eq!(requests[0].cache_key, requests[1].cache_key);
}

#[tokio::test]
async fn sessions_that_open_with_the_same_prefix_share_their_cache_key() {
    let provider = ScriptedProvider::new(vec![
        text_reply("a", 1, 1),
        text_reply("b", 1, 1),
        text_reply("c", 1, 1),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let core = Core::new(config(provider.clone(), dir.path()));
    let other = Core::new(AgentConfig {
        system: "another system".into(),
        ..config(provider.clone(), dir.path())
    });
    let mut first = Harness::resume(&core, SessionId("first".into()), Vec::new());
    let mut second = Harness::resume(&core, SessionId("second".into()), Vec::new());
    let mut third = Harness::resume(&other, SessionId("third".into()), Vec::new());

    for session in [&mut first, &mut second, &mut third] {
        session.prompt("hi").await;
        session.turn().await;
    }

    let keys: Vec<_> = provider
        .requests()
        .into_iter()
        .map(|request| request.cache_key.unwrap())
        .collect();
    assert_eq!(keys[0], keys[1]);
    assert_ne!(keys[0], keys[2]);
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
                is_error: false,
                refusal: None,
                masked: 0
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
    let history = sent(&requests[1]);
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
async fn a_secret_a_tool_returns_is_masked_for_the_model_the_journal_and_the_events() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("deploy.log");
    // A fake token, made at run time.
    let token: String = ["ghp_", &"aB3".repeat(12)].concat();
    std::fs::write(&file, format!("pushed with {token}\n")).unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply("toolu_1", "Read", json!({ "file_path": file }), usage(1, 1)),
        text_reply("done", 1, 1),
    ]);
    let journal = Arc::new(MemoryJournal::default());
    let mut core = Harness::open(AgentConfig {
        journal: Some(journal.clone()),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("read deploy.log").await;
    let events = core.turn().await;

    let shown = "     1\tpushed with ghp_\u{2026}[masked]";
    let result = events
        .iter()
        .find_map(|event| match event {
            Event::ToolResult {
                content, masked, ..
            } => Some((content.text(), *masked)),
            _ => None,
        })
        .unwrap();
    assert_eq!(result, (shown.to_owned(), 1));
    let sent = format!("{:?}", provider.requests()[1].messages.messages());
    let journaled = format!("{:?}", journal.of(&sid()));
    for seen in [sent, journaled] {
        assert!(!seen.contains(&token), "{seen}");
        assert!(seen.contains("ghp_\u{2026}[masked]"), "{seen}");
    }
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

    let second = sent(&provider.requests()[1]);
    assert_eq!(second.len(), 3);
    assert_eq!(second[2].content, [ContentBlock::text("second")]);
}

#[tokio::test]
async fn tool_outside_allowed_tools_is_not_announced_and_cannot_run() {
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
    let mut core = Harness::start(provider.clone(), dir.path(), Some(vec!["Read".into()]));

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
        results[0].1 && results[0].0.contains("Unknown tool: Bash"),
        "{results:?}"
    );
    assert!(
        results[1].1 && results[1].0.contains("Unknown tool: Nope"),
        "{results:?}"
    );
    assert!(!marker.exists());
    for request in provider.requests() {
        let names = request.tools.iter().map(|tool| tool.name.as_str());
        assert_eq!(names.collect::<Vec<_>>(), ["Read"]);
    }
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

    core.interrupt().await;
    core.prompt("sleep please").await;
    assert!(matches!(core.next().await, Event::ToolCall { .. }));
    core.interrupt().await;

    assert_eq!(
        core.next().await,
        Event::Interrupted {
            session_id: sid(),
            interruption: Interruption::new(Vec::new(), 0, vec!["toolu_1".into()], 0),
        }
    );

    core.prompt("are you there?").await;
    let events = core.turn().await;
    assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));
    // The call that never finished is answered as interrupted, then comes the new prompt.
    let history = sent(&provider.requests()[1]);
    assert_eq!(history.len(), 3, "{history:?}");
    assert_eq!(
        history[2].content,
        [
            ContentBlock::ToolResult {
                tool_use_id: "toolu_1".into(),
                content: INTERRUPTED.into(),
                is_error: true,
            },
            ContentBlock::text("are you there?")
        ]
    );
}

#[tokio::test]
async fn an_interrupted_turn_says_what_it_kept_and_resumes_where_it_was_cut() {
    let dir = tempfile::tempdir().unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply("toolu_1", "Bash", json!({ "command": "true" }), usage(5, 5)),
        tool_reply(
            "toolu_2",
            "Bash",
            json!({ "command": "sleep 60" }),
            usage(5, 5),
        ),
        text_reply("went on", 1, 1),
    ]);
    let mut core = Harness::start(provider.clone(), dir.path(), None);

    core.prompt("work").await;
    loop {
        if let Event::ToolCall { id, .. } = core.next().await
            && id == "toolu_2"
        {
            break;
        }
    }
    core.interrupt().await;
    let Event::Interrupted { interruption, .. } = core.next().await else {
        panic!("the turn is interrupted");
    };
    assert_eq!(interruption.results(), 1, "the first call kept its result");
    assert_eq!(interruption.cut(), ["toolu_2"]);

    core.commands.send(Command::Resume).await.unwrap();
    assert!(matches!(
        core.turn().await.last(),
        Some(Event::TurnEnd { .. })
    ));
    let history = sent(&provider.requests()[2]);
    let last = history.last().unwrap();
    assert!(matches!(
        &last.content[0],
        ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == "toolu_2"
    ));
    let ContentBlock::Text { text, .. } = last.content.last().unwrap() else {
        panic!("the resume follows the cut call: {last:?}");
    };
    assert!(text.contains("interrupted you"), "{text}");

    core.commands.send(Command::StopBackground).await.unwrap();
    assert_eq!(
        core.next().await,
        Event::BackgroundStopped {
            session_id: sid(),
            count: 0
        }
    );
}

#[tokio::test]
async fn a_prompt_sent_during_a_turn_steers_it_after_the_tools_and_one_sent_idle_opens_a_turn() {
    let dir = tempfile::tempdir().unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply(
            "toolu_1",
            "Bash",
            json!({ "command": "sleep 1" }),
            usage(5, 5),
        ),
        text_reply("done, with the CLI too", 1, 1),
        text_reply("next done", 1, 1),
    ]);
    let mut core = Harness::start(provider.clone(), dir.path(), None);

    core.prompt("fix it").await;
    assert!(matches!(core.next().await, Event::ToolCall { .. }));
    let enqueue = |text: &str| Command::Enqueue {
        text: text.into(),
        images: Vec::new(),
        after_turn: false,
        prepared: None,
        now: false,
    };
    core.commands.send(enqueue("also the CLI")).await.unwrap();
    let events = core.turn().await;

    let queue = |texts: &[&str]| {
        let prompts = texts
            .iter()
            .map(|text| text.to_string())
            .collect::<Vec<_>>();
        events.iter().position(|event| {
            matches!(event, Event::Queue { prompts: queued, .. }
            if queued.iter().map(QueuedPrompt::text).eq(prompts.iter().map(String::as_str)))
        })
    };
    let steered = events.iter().position(|event| {
        *event
            == Event::Delivered {
                session_id: sid(),
                text: "also the CLI".into(),
                delivery: Delivery::Steered,
            }
    });
    let (queued, steered, emptied) = (queue(&["also the CLI"]), steered, queue(&[]));
    assert!(
        queued.unwrap() < steered.unwrap() && steered < emptied,
        "{events:?}"
    );
    let history = sent(&provider.requests()[1]);
    let ContentBlock::Text { text, .. } = history[2].content.last().unwrap() else {
        panic!("the steer follows the results: {history:?}");
    };
    assert!(text.contains("The user sent the following message:\nalso the CLI"));

    core.commands.send(enqueue("next")).await.unwrap();
    let events = core.turn().await;
    assert!(
        matches!(&events[1], Event::Delivered { text, delivery: Delivery::Turn, .. } if text == "next"),
        "{events:?}"
    );
    assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));
}

/// What a resume reads back is what was journaled, and the model gets the same conversation as
/// the interrupted session would have sent.
#[tokio::test]
async fn an_interrupted_session_resumes_from_its_journal() {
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
    let journal = Arc::new(MemoryJournal::default());
    let core = Core::new(AgentConfig {
        journal: Some(journal.clone()),
        ..config(provider.clone(), dir.path())
    });
    let mut first = Harness::resume(&core, sid(), Vec::new());
    first.prompt("sleep please").await;
    assert!(matches!(first.next().await, Event::ToolCall { .. }));
    first.interrupt().await;
    assert!(matches!(first.next().await, Event::Interrupted { .. }));
    drop(first);

    let journaled = journal.of(&sid());
    assert_eq!(journaled.len(), 2, "the prompt and the call: {journaled:?}");
    let mut again = Harness::resume(&core, sid(), journaled.clone());
    again.prompt("are you there?").await;
    assert!(matches!(
        again.turn().await.last(),
        Some(Event::TurnEnd { .. })
    ));

    // The call is answered as interrupted, in the same user message as the new prompt.
    let mut expected = journaled;
    expected.push(Message {
        role: Role::User,
        content: vec![
            ContentBlock::ToolResult {
                tool_use_id: "toolu_1".into(),
                content: INTERRUPTED.into(),
                is_error: true,
            },
            ContentBlock::text("are you there?"),
        ],
    });
    assert_eq!(sent(&provider.requests()[1]), expected);
    assert_eq!(journal.of(&sid()).len(), 4);
}

#[tokio::test]
async fn assistant_messages_come_before_their_tool_calls_and_go_to_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply("toolu_1", "Nope", json!({}), usage(7, 3)),
        text_reply("done", 1, 1),
    ]);
    let journal = Arc::new(MemoryJournal::default());
    let mut core = Harness::open(AgentConfig {
        journal: Some(journal.clone()),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("go").await;
    let Event::AssistantMessage {
        message,
        usage: call_usage,
        stop_reason,
        ..
    } = core.next_raw().await
    else {
        panic!("the message comes first");
    };
    assert!(matches!(core.next_raw().await, Event::ToolCall { .. }));
    core.turn().await;

    assert_eq!(call_usage, usage(7, 3));
    assert_eq!(stop_reason, StopReason::ToolUse);
    let journaled = journal.of(&sid());
    assert_eq!(journaled.len(), 4);
    assert_eq!(journaled[1], message);
}

#[tokio::test]
async fn max_turns_ends_the_turn_in_place_of_the_next_call() {
    let dir = tempfile::tempdir().unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply("toolu_1", "Nope", json!({}), usage(1, 1)),
        text_reply("never", 1, 1),
    ]);
    let mut core = Harness::open(AgentConfig {
        max_turns: Some(1),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("go").await;
    let events = core.turn().await;

    assert!(
        matches!(events.last(), Some(Event::Error { message, .. }) if message == MAX_TURNS),
        "{events:?}"
    );
    assert_eq!(provider.requests().len(), 1);
}

/// Waits until `parties` calls are inside it: calls run one after the other never get there.
struct Meet {
    barrier: Arc<tokio::sync::Barrier>,
    concurrent: bool,
}

impl Tool for Meet {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: if self.concurrent { "Meet" } else { "Alone" }.into(),
            description: String::new(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn concurrent(&self) -> bool {
        self.concurrent
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            if self.concurrent {
                self.barrier.wait().await;
            }
            Ok(input["n"].to_string())
        })
    }
}

#[tokio::test]
async fn concurrent_tools_of_a_message_run_together_and_answer_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let call = |n: u32, name: &str| ContentBlock::ToolUse {
        id: format!("t{n}"),
        name: name.into(),
        input: json!({ "n": n }),
    };
    let calls = vec![
        call(1, "Meet"),
        call(2, "Meet"),
        call(3, "Meet"),
        call(4, "Alone"),
    ];
    let provider = ScriptedProvider::new(vec![
        vec![Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: calls,
            },
            usage: usage(1, 1),
            stop_reason: StopReason::ToolUse,
        })],
        text_reply("done", 1, 1),
    ]);
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let mut core = Harness::open(AgentConfig {
        tools: Arc::new(move || {
            let mut tools = ToolRegistry::new();
            for concurrent in [true, false] {
                tools.register(Meet {
                    barrier: barrier.clone(),
                    concurrent,
                });
            }
            tools
        }),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("go").await;
    let events = core.turn().await;

    let order = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolCall { id, .. } => Some(format!("call {id}")),
            Event::ToolResult { id, content, .. } => Some(format!("{id}={}", content.text())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            "call t1", "call t2", "call t3", "t1=1", "t2=2", "t3=3", "call t4", "t4=4"
        ]
    );
}

/// A command that changed a file behind the model's back.
struct Editing;

fn edits() -> BashEditDiff {
    serde_json::from_value(json!({
        "files": [{"filePath": "/p/a.rs", "hunks": [], "created": true}],
        "moreFiles": 0,
        "changedFiles": ["/p/a.rs"],
    }))
    .unwrap()
}

impl Tool for Editing {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Bash".into(),
            description: String::new(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Ok("done".into()) })
    }

    fn call_reported(&self, _input: Value) -> ReportedCall<'_> {
        ReportedCall::reported(Box::pin(async {
            Reported::new(Ok("done".into()))
                .with_edits(Some(edits()))
                .with_security(vec![accord()])
        }))
    }
}

/// The judge let the call run.
fn accord() -> SecurityEvent {
    use tmrw_tools::security::{JudgeDecision, JudgeMode, JudgeOpinion};
    let decision = JudgeDecision::Allow {
        reason: "plain work".into(),
    };
    let opinion = JudgeOpinion::new(
        "Bash",
        "t1",
        JudgeMode::On,
        "small-model",
        decision,
        9,
        None,
    );
    SecurityEvent::Judge(opinion)
}

#[tokio::test]
async fn the_files_a_command_changed_and_its_security_follow_its_result_for_the_host_only() {
    let dir = tempfile::tempdir().unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply("t1", "Bash", json!({}), usage(1, 1)),
        text_reply("done", 1, 1),
    ]);
    let mut core = Harness::open(AgentConfig {
        tools: Arc::new(|| {
            let mut tools = ToolRegistry::new();
            tools.register(Editing);
            tools
        }),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("go").await;
    let events = core.turn().await;

    let at = events
        .iter()
        .position(|event| matches!(event, Event::ToolResult { .. }))
        .unwrap();
    assert_eq!(
        events[at + 1],
        Event::BashEditDiff {
            session_id: sid(),
            id: "t1".into(),
            diff: edits(),
        }
    );
    // The security decisions about the call come next, for the host as well.
    assert_eq!(
        events[at + 2],
        Event::Security {
            session_id: sid(),
            id: "t1".into(),
            event: accord(),
        }
    );
    let sent = format!("{:?}", provider.requests());
    assert!(!sent.contains("a.rs"), "the model does not get it");
    assert!(!sent.contains("plain work"), "nor the judge's reason");
}

/// A tool that asks the user before it does anything, as the permission guard of a host does.
struct Ask;

impl Tool for Ask {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Ask".into(),
            description: String::new(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async {
            let question = Question {
                tool: "Ask".into(),
                agent: None,
                topic: tmrw_core::Topic::Call {
                    summary: "rm -rf build".into(),
                    reason: "needs approval".into(),
                    rule: Some("Ask".into()),
                    caution: None,
                },
            };
            match ask_user(question).await {
                Some(Answer::Allow | Answer::AllowIn { .. }) => Ok("allowed".into()),
                Some(Answer::Deny { instruction }) => Err(format!("denied: {instruction:?}")),
                Some(Answer::Replied { .. }) => Err("replied".into()),
                Some(Answer::Edited { updated_input }) => Ok(format!("edited: {updated_input}")),
                None => Err("nobody to ask".into()),
            }
        })
    }
}

fn asking_core(provider: Arc<ScriptedProvider>, dir: &std::path::Path) -> Harness {
    Harness::open(AgentConfig {
        tools: Arc::new(|| {
            let mut tools = ToolRegistry::new();
            tools.register(Ask);
            tools
        }),
        ..config(provider, dir)
    })
}

fn ask_script() -> Vec<Script> {
    vec![
        tool_reply("t1", "Ask", json!({}), usage(1, 1)),
        text_reply("done", 1, 1),
    ]
}

impl Harness {
    /// The permission request the session is waiting on: its id and what it asks.
    async fn request(&mut self) -> (String, Question) {
        loop {
            match self.next().await {
                Event::PermissionRequest { id, question, .. } => return (id, question),
                event @ (Event::TurnEnd { .. } | Event::Error { .. }) => {
                    panic!("the turn ended without a question: {event:?}")
                }
                _ => {}
            }
        }
    }

    async fn reply(&self, id: &str, answer: Answer) {
        self.commands
            .send(Command::Permission {
                id: id.into(),
                answer,
            })
            .await
            .unwrap();
    }
}

fn result_of(events: &[Event]) -> (String, bool) {
    events
        .iter()
        .find_map(|event| match event {
            Event::ToolResult {
                content, is_error, ..
            } => Some((content.text(), *is_error)),
            _ => None,
        })
        .expect("the call has a result")
}

#[tokio::test]
async fn a_tool_that_asks_waits_for_the_answer_and_runs_on_allow() {
    let provider = ScriptedProvider::new(ask_script());
    let dir = tempfile::tempdir().unwrap();
    let mut core = asking_core(provider, dir.path());

    core.prompt("go").await;
    let (id, question) = core.request().await;
    assert_eq!(id, "perm-1");
    assert!(
        matches!(&question.topic, tmrw_core::Topic::Call { summary, .. } if summary == "rm -rf build")
    );
    assert_eq!(question.agent, None);
    core.reply(&id, Answer::Allow).await;

    let events = core.turn().await;
    assert_eq!(result_of(&events), ("allowed".into(), false));
    assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));
}

#[tokio::test]
async fn a_refusal_reaches_the_tool_with_what_the_user_said() {
    let provider = ScriptedProvider::new(ask_script());
    let dir = tempfile::tempdir().unwrap();
    let mut core = asking_core(provider, dir.path());

    core.prompt("go").await;
    let (id, _) = core.request().await;
    core.reply(
        &id,
        Answer::Deny {
            instruction: Some("use ls".into()),
        },
    )
    .await;

    let events = core.turn().await;
    assert_eq!(
        result_of(&events),
        ("denied: Some(\"use ls\")".into(), true)
    );
}

#[tokio::test]
async fn an_answer_for_another_id_changes_nothing() {
    let provider = ScriptedProvider::new(ask_script());
    let dir = tempfile::tempdir().unwrap();
    let mut core = asking_core(provider, dir.path());

    core.prompt("go").await;
    let (id, _) = core.request().await;
    core.reply("perm-99", Answer::Allow).await;
    core.reply(&id, Answer::Deny { instruction: None }).await;

    let events = core.turn().await;
    assert_eq!(result_of(&events), ("denied: None".into(), true));
}

#[tokio::test]
async fn an_interrupt_ends_a_turn_that_waits_for_an_answer_and_a_late_answer_is_ignored() {
    let provider = ScriptedProvider::new(vec![
        tool_reply("t1", "Ask", json!({}), usage(1, 1)),
        text_reply("again", 1, 1),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let mut core = asking_core(provider, dir.path());

    core.prompt("go").await;
    let (id, _) = core.request().await;
    core.interrupt().await;
    assert!(matches!(
        core.turn().await.last(),
        Some(Event::Interrupted { .. })
    ));

    core.reply(&id, Answer::Allow).await;
    core.prompt("again").await;
    assert!(matches!(
        core.turn().await.last(),
        Some(Event::TurnEnd { .. })
    ));
}

#[tokio::test]
async fn a_tool_without_anyone_to_ask_is_told_so() {
    let question = Question {
        tool: "Ask".into(),
        agent: None,
        topic: tmrw_core::Topic::Call {
            summary: String::new(),
            reason: String::new(),
            rule: None,
            caution: None,
        },
    };

    assert_eq!(ask_user(question).await, None);
}

#[tokio::test]
async fn sessions_run_independently() {
    let provider = ScriptedProvider::new(vec![text_reply("a", 1, 1), text_reply("b", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let core = Core::new(config(provider.clone(), dir.path()));

    let mut sessions =
        ["a", "b"].map(|id| Harness::resume(&core, SessionId(id.into()), Vec::new()));
    for session in &sessions {
        session.prompt("hi").await;
    }
    let mut ended = Vec::new();
    for session in &mut sessions {
        if let Some(Event::TurnEnd { session_id, .. }) = session.turn().await.pop() {
            ended.push(session_id.0);
        }
    }

    assert_eq!(ended, ["a", "b"]);
    assert!(
        provider
            .requests()
            .iter()
            .all(|request| request.messages.len() == 1)
    );
}

/// Streams a long answer to the prompt "talk" and a short one to the others.
struct Chatty;

impl Provider for Chatty {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let talk = Message {
            role: Role::User,
            content: vec![ContentBlock::text("talk")],
        };
        let deltas = if request
            .messages
            .iter()
            .any(|message| message.message() == talk)
        {
            10_000
        } else {
            1
        };
        let mut script = (0..deltas)
            .map(|_| Ok(StreamEvent::TextDelta { text: "x".into() }))
            .collect::<Vec<_>>();
        script.extend(text_reply("x", 1, 1).into_iter().skip(1));
        futures::stream::iter(script).boxed()
    }
}

#[tokio::test]
async fn a_client_that_does_not_read_holds_back_only_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::new(config(Arc::new(Chatty), dir.path()));
    let slow = Harness::resume(&core, SessionId("slow".into()), Vec::new());
    let mut fast = Harness::resume(&core, SessionId("fast".into()), Vec::new());

    // Nobody reads the slow session: its channel fills up and its turn waits.
    slow.prompt("talk").await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    for _ in 0..3 {
        fast.prompt("hi").await;
        assert!(matches!(
            fast.turn().await.last(),
            Some(Event::TurnEnd { .. })
        ));
    }
    drop(slow);
}

#[tokio::test]
async fn resume_starts_the_session_with_the_given_history() {
    let provider = ScriptedProvider::new(vec![text_reply("again", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let history = vec![
        Message {
            role: Role::User,
            content: vec![ContentBlock::text("one")],
        },
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text("two")],
        },
    ];

    let mut core = Harness::resume(
        &Core::new(config(provider.clone(), dir.path())),
        sid(),
        history.clone(),
    );
    core.prompt("three").await;
    core.turn().await;

    let first = sent(&provider.requests()[0]);
    assert_eq!(first[..2], history);
    assert_eq!(first.len(), 3);
}

/// The bytes the core journals are the ones the requests send: a message is serialized once.
#[tokio::test]
async fn a_requests_messages_are_the_bytes_that_were_journaled() {
    let dir = tempfile::tempdir().unwrap();
    let provider = ScriptedProvider::new(vec![
        tool_reply("toolu_1", "Nope", json!({}), usage(1, 1)),
        text_reply("done", 1, 1),
    ]);
    let journal = Arc::new(MemoryJournal::default());
    let mut core = Harness::open(AgentConfig {
        journal: Some(journal.clone()),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("go").await;
    core.turn().await;

    let journaled = journal.bytes_of(&sid());
    assert_eq!(journaled.len(), 4);
    let request = &provider.requests()[1];
    assert_eq!(request.messages.len(), 3);
    for (sent, written) in request.messages.iter().zip(&journaled) {
        assert!(
            std::ptr::eq(sent.content_json(), written.content_json()),
            "{sent:?} was serialized again"
        );
    }
}

/// A journal message that cannot be read stops the resume, naming the session and the message,
/// instead of resuming a conversation that lacks it.
#[tokio::test]
async fn a_session_does_not_start_on_a_message_it_cannot_read() {
    let ok = row(&Message {
        role: Role::User,
        content: vec![ContentBlock::text("go")],
    });
    let broken = |json: &str| JournaledMessage {
        role: Role::Assistant,
        json: json.into(),
    };

    for json in ["not json", r#"[{"type":"hologram"}]"#] {
        let error = ResumedHistory::replay(&sid(), vec![ok.clone(), broken(json)], Vec::new())
            .err()
            .expect("the history is refused");
        let message = error.to_string();
        assert!(message.contains(&sid().0), "{message}");
        assert!(message.contains("message 2"), "{message}");
    }
}

/// A scripted provider whose model has a prompt cache.
struct CachingProvider(Arc<ScriptedProvider>);

impl Provider for CachingProvider {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.0.stream(request)
    }

    fn capabilities(&self, _: &str) -> Capabilities {
        Capabilities {
            cache: CacheMode::Breakpoints,
            ..Capabilities::default()
        }
    }
}

fn cached_reply(
    text: &str,
    input: u64,
    read: u64,
    written: u64,
    miss: Option<CacheMiss>,
) -> Script {
    let mut script: Script = miss
        .map(|miss| Ok(StreamEvent::CacheMiss(miss)))
        .into_iter()
        .collect();
    script.push(Ok(StreamEvent::MessageDone {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text(text)],
        },
        usage: Usage {
            input_tokens: input,
            output_tokens: 5,
            cache_read_input_tokens: read,
            cache_creation_input_tokens: written,
            ..Usage::default()
        },
        stop_reason: StopReason::EndTurn,
    }));
    script
}

fn miss(cause: tmrw_provider::MissCause) -> CacheMiss {
    CacheMiss {
        cause,
        idle_secs: None,
    }
}

/// Each call of a session with a cache has its turn, journaled and sent before the message; a
/// move to another account explains the miss it causes.
#[tokio::test]
async fn each_call_has_a_cache_turn_with_the_cause_of_its_miss() {
    use tmrw_provider::MissCause;
    let dir = tempfile::tempdir().unwrap();
    let scripted = ScriptedProvider::new(vec![
        cached_reply("one", 10, 0, 900, Some(miss(MissCause::FirstTurn))),
        cached_reply("two", 20, 900, 100, None),
        {
            let mut script = vec![Ok(StreamEvent::AccountSwitch(AccountSwitch {
                provider: "anthropic".into(),
                from: "a".into(),
                to: "b".into(),
                reason: "five_hour window exhausted".into(),
            }))];
            script.extend(cached_reply(
                "three",
                30,
                0,
                1_000,
                Some(miss(MissCause::Unknown)),
            ));
            script
        },
    ]);
    let journal = Arc::new(MemoryJournal::default());
    let mut core = Harness::open(AgentConfig {
        journal: Some(journal.clone()),
        ..config(Arc::new(CachingProvider(scripted)), dir.path())
    });

    let mut turns = Vec::new();
    for prompt in ["a", "b", "c"] {
        core.prompt(prompt).await;
        loop {
            match core.next_any().await {
                Event::CacheTurn { turn, .. } => turns.push(turn),
                Event::TurnEnd { .. } => break,
                _ => {}
            }
        }
    }

    let causes: Vec<_> = turns.iter().map(|turn| turn.miss).collect();
    assert_eq!(
        causes,
        [
            Some(MissCause::FirstTurn),
            None,
            Some(MissCause::AccountSwitched)
        ]
    );
    assert_eq!(
        (turns[1].read, turns[1].written, turns[1].input),
        (900, 100, 20)
    );
    assert_eq!(journal.cache_turns(), turns);
}

/// A call that no provider counted has no cache turn, and a model without a cache never misses.
#[tokio::test]
async fn a_model_without_a_cache_has_no_miss() {
    let dir = tempfile::tempdir().unwrap();
    let provider = ScriptedProvider::new(vec![text_reply("Hello!", 10, 3)]);
    let mut core = Harness::start(provider, dir.path(), None);

    core.prompt("hi").await;
    let mut turn = None;
    loop {
        match core.next_any().await {
            Event::CacheTurn { turn: seen, .. } => turn = Some(seen),
            Event::TurnEnd { .. } => break,
            _ => {}
        }
    }

    assert_eq!(turn.map(|turn| turn.miss), Some(None));
}

/// `Command::Context` answers with the parts of the request, the window and the cache of the
/// session so far, and changes nothing.
#[tokio::test]
async fn the_context_command_reports_the_parts_and_the_cache() {
    use tmrw_provider::MissCause;
    let dir = tempfile::tempdir().unwrap();
    let scripted = ScriptedProvider::new(vec![
        cached_reply("one", 100, 0, 9_000, Some(miss(MissCause::FirstTurn))),
        cached_reply("two", 100, 9_000, 200, None),
    ]);
    let mut core = Harness::open(AgentConfig {
        model: "claude-sonnet-4-5".into(),
        system: "s".repeat(4_000).into(),
        ..config(Arc::new(CachingProvider(scripted.clone())), dir.path())
    });
    for prompt in ["a".repeat(2_000), "b".into()] {
        core.prompt(&prompt).await;
        core.turn().await;
    }

    core.commands.send(Command::Context).await.unwrap();
    let Event::Context { report, .. } = core.next().await else {
        panic!("the report comes next");
    };

    assert_eq!(report.window, 128_000);
    assert_eq!(report.parts.system, 1_000);
    assert!(report.parts.history >= 500, "{:?}", report.parts);
    assert!(
        report.parts.tools > 0 && report.parts.tool_outputs == 0,
        "{:?}",
        report.parts
    );
    assert_eq!(report.measured, Some(9_300));
    assert_eq!(report.cache.turns, 2);
    assert_eq!(report.cache.misses, [(MissCause::FirstTurn, 1)]);
    assert_eq!((report.cache.read, report.cache.written), (9_000, 9_200));
    let rate = report.cache.hit_rate().unwrap();
    assert!((rate - 9_000.0 / 18_400.0).abs() < 1e-9, "{rate}");
    assert!(report.cache.saved_usd.is_some());
    assert_eq!(
        scripted.requests().len(),
        2,
        "the report does not call the model"
    );
}

/// A scripted provider whose model reads images.
struct Seeing(Arc<ScriptedProvider>);

impl Provider for Seeing {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.0.stream(request)
    }

    fn capabilities(&self, _: &str) -> Capabilities {
        Capabilities {
            images: true,
            ..Capabilities::default()
        }
    }
}

fn picture(bytes: usize) -> ImageSource {
    ImageSource::base64("image/png", &vec![7; bytes])
}

#[tokio::test]
async fn a_prompt_with_an_image_is_one_message_journaled_once_and_replayed_with_the_same_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let scripted =
        ScriptedProvider::new(vec![text_reply("a cat", 1, 1), text_reply("still", 1, 1)]);
    let journal = Arc::new(MemoryJournal::default());
    let configured = || AgentConfig {
        journal: Some(journal.clone()),
        ..config(Arc::new(Seeing(scripted.clone())), dir.path())
    };
    let image = picture(4_000);
    let mut core = Harness::open(configured());

    core.prompt_with("what is it?", vec![image.clone()]).await;
    core.turn().await;

    let journaled = journal.bytes_of(&sid());
    assert_eq!(
        journaled[0].message().content,
        [
            ContentBlock::Image {
                source: image.clone()
            },
            ContentBlock::text("what is it?"),
        ]
    );
    assert!(std::ptr::eq(
        scripted.requests()[0].messages[0].content_json(),
        journaled[0].content_json()
    ));

    // A resume reads the rows back: the next request holds the same bytes, so the cache holds.
    let rows = journaled
        .iter()
        .map(|message| JournaledMessage {
            role: message.message().role,
            json: message.content_json().to_owned(),
        })
        .collect();
    let history = ResumedHistory::replay(&sid(), rows, Vec::new()).expect("a readable journal");
    let (commands, events) = Core::new(configured()).open(sid(), history);
    let mut resumed = Harness { commands, events };
    resumed.prompt("and now?").await;
    resumed.turn().await;

    let again = &scripted.requests()[1];
    assert_eq!(
        again.messages[0].content_json(),
        journaled[0].content_json()
    );
    assert_eq!(again.messages.len(), 3);
    assert_eq!(
        journal
            .bytes_of(&sid())
            .iter()
            .filter(|message| message.image_count() > 0)
            .count(),
        1,
        "the image is written once"
    );
}

#[tokio::test]
async fn a_prompt_with_an_image_is_refused_before_anything_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        // The model does not read images.
        (false, picture(10), "does not read images"),
        (
            true,
            picture(ImageSource::MAX_BYTES + 1),
            "over the 5 MB limit",
        ),
        (
            true,
            ImageSource::base64("image/tiff", b"x"),
            "unsupported image type",
        ),
    ];
    for (sees, image, reason) in cases {
        let scripted = ScriptedProvider::new(vec![text_reply("ok", 1, 1)]);
        let provider: Arc<dyn Provider> = if sees {
            Arc::new(Seeing(scripted.clone()))
        } else {
            scripted.clone()
        };
        let journal = Arc::new(MemoryJournal::default());
        let mut core = Harness::open(AgentConfig {
            journal: Some(journal.clone()),
            ..config(provider, dir.path())
        });

        core.prompt_with("look", vec![image]).await;
        let events = core.turn().await;

        let [
            Event::Error {
                kind: ErrorKind::InvalidRequest,
                message,
                ..
            },
        ] = &events[..]
        else {
            panic!("{events:?}");
        };
        assert!(message.contains(reason), "{message}");
        assert!(journal.bytes_of(&sid()).is_empty());
        assert!(scripted.requests().is_empty());

        // The session is still usable.
        core.prompt("hi").await;
        assert!(matches!(
            core.turn().await.last(),
            Some(Event::TurnEnd { .. })
        ));
    }
}

#[tokio::test]
async fn an_image_weighs_its_tokens_in_the_context_and_not_its_base64() {
    let dir = tempfile::tempdir().unwrap();
    let scripted = ScriptedProvider::new(vec![text_reply("big", 1, 1)]);
    let mut core = Harness::open(config(Arc::new(Seeing(scripted)), dir.path()));

    core.prompt_with("look", vec![picture(ImageSource::MAX_BYTES)])
        .await;
    core.turn().await;
    core.commands.send(Command::Context).await.unwrap();
    let Event::Context { report, .. } = core.next().await else {
        panic!("the report comes next");
    };

    // 5 MB of base64 is about 7 million characters: the image counts for far less.
    assert!(report.parts.history < 100_000, "{:?}", report.parts);
}

/// A scripted provider whose model takes the effort as an item of the conversation.
struct Updating(Arc<ScriptedProvider>);

impl Provider for Updating {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.0.stream(request)
    }

    fn effort_update(&self, _: &str, effort: Effort) -> Option<ContentBlock> {
        tmrw_provider::effort_update("gpt-6-luna", effort)
    }
}

/// On a model with an item for it, a new effort joins the conversation and the requests keep
/// the effort they had, so that their prefix does not change.
#[tokio::test]
async fn a_new_effort_joins_the_conversation_of_a_model_that_takes_updates() {
    let dir = tempfile::tempdir().unwrap();
    let scripted = ScriptedProvider::new(vec![text_reply("one", 1, 1), text_reply("two", 1, 1)]);
    let mut core = Harness::open(config(Arc::new(Updating(scripted.clone())), dir.path()));

    core.prompt("a").await;
    core.turn().await;
    core.commands
        .send(Command::Effort {
            effort: Effort::High,
        })
        .await
        .unwrap();
    core.prompt("b").await;
    core.turn().await;

    let requests = scripted.requests();
    assert_eq!(requests[1].effort, None);
    let updates = sent(&requests[1])
        .iter()
        .flat_map(|message| &message.content)
        .filter(|block| block.is_configuration_update())
        .count();
    assert_eq!(updates, 1);
}

/// Without such an item, the requests carry the new effort.
#[tokio::test]
async fn a_new_effort_goes_with_the_requests_of_a_model_without_updates() {
    let dir = tempfile::tempdir().unwrap();
    let scripted = ScriptedProvider::new(vec![text_reply("one", 1, 1), text_reply("two", 1, 1)]);
    let mut core = Harness::start(scripted.clone(), dir.path(), None);

    core.prompt("a").await;
    core.turn().await;
    core.commands
        .send(Command::Effort {
            effort: Effort::High,
        })
        .await
        .unwrap();
    core.prompt("b").await;
    core.turn().await;

    let requests = scripted.requests();
    assert_eq!(requests[0].effort, None);
    assert_eq!(requests[1].effort, Some(Effort::High));
    assert!(
        sent(&requests[1])
            .iter()
            .flat_map(|message| &message.content)
            .all(|block| !block.is_configuration_update())
    );
}

/// A scripted provider whose model takes the effort as a system message of the conversation.
struct Noticing(Arc<ScriptedProvider>);

impl Provider for Noticing {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        self.0.stream(request)
    }

    fn capabilities(&self, _: &str) -> Capabilities {
        Capabilities {
            system_messages: true,
            ..Capabilities::default()
        }
    }

    fn effort_notice(&self, _: &str, effort: Effort) -> Option<tmrw_provider::SystemNotice> {
        Some(tmrw_provider::SystemNotice::effort(effort))
    }
}

fn system_messages(request: &Request) -> Vec<Message> {
    sent(request)
        .into_iter()
        .filter(|message| message.role == Role::System)
        .collect()
}

/// On a model that takes it, a new effort is a system message after the last turn, and the
/// requests keep the effort they began with.
#[tokio::test]
async fn a_new_effort_is_a_system_message_for_a_model_that_takes_them() {
    let dir = tempfile::tempdir().unwrap();
    let scripted = ScriptedProvider::new(vec![text_reply("one", 1, 1), text_reply("two", 1, 1)]);
    let mut core = Harness::open(config(Arc::new(Noticing(scripted.clone())), dir.path()));

    core.prompt("a").await;
    core.turn().await;
    core.commands
        .send(Command::Effort {
            effort: Effort::High,
        })
        .await
        .unwrap();
    core.prompt("b").await;
    core.turn().await;

    let requests = scripted.requests();
    assert!(system_messages(&requests[0]).is_empty());
    assert_eq!(requests[1].effort, None);
    assert_eq!(
        system_messages(&requests[1]),
        [tmrw_provider::SystemNotice::effort(Effort::High).message()]
    );
}

/// The same effort asked twice says nothing the second time.
#[tokio::test]
async fn the_effort_already_in_force_is_not_said_again() {
    let dir = tempfile::tempdir().unwrap();
    let scripted = ScriptedProvider::new(vec![
        text_reply("one", 1, 1),
        text_reply("two", 1, 1),
        text_reply("three", 1, 1),
    ]);
    let mut core = Harness::open(config(Arc::new(Noticing(scripted.clone())), dir.path()));

    core.prompt("a").await;
    core.turn().await;
    for prompt in ["b", "c"] {
        core.commands
            .send(Command::Effort {
                effort: Effort::High,
            })
            .await
            .unwrap();
        core.prompt(prompt).await;
        core.turn().await;
    }

    assert_eq!(system_messages(&scripted.requests()[2]).len(), 1);
}

struct Stub(&'static str);

impl Tool for Stub {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: self.0.into(),
            description: "a tool of a server".into(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Ok("called".into()) })
    }
}

/// What a factory does with MCP tools: deferred, and a search over them, before `allowed_tools`.
fn tools_with_two_deferred(cwd: &std::path::Path) -> ToolRegistry {
    let mut tools = ToolRegistry::core(cwd);
    tools.register_deferred(Stub("mcp__srv__kept"));
    tools.register_deferred(Stub("mcp__srv__left"));
    tools.enable_tool_search(true);
    tools
}

#[tokio::test]
async fn a_deferred_tool_outside_allowed_tools_is_neither_announced_nor_found() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_path_buf();
    let provider = ScriptedProvider::new(vec![
        tool_reply(
            "t1",
            "ToolSearch",
            json!({ "query": "select:mcp__srv__left" }),
            usage(1, 1),
        ),
        tool_reply("t2", "mcp__srv__left", json!({}), usage(1, 1)),
        text_reply("ok", 1, 1),
    ]);
    let mut core = Harness::open(AgentConfig {
        tools: Arc::new(move || tools_with_two_deferred(&cwd)),
        allowed_tools: Some(vec![
            "Read".into(),
            "ToolSearch".into(),
            "mcp__srv__kept".into(),
        ]),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("go").await;
    let events = core.turn().await;

    let announced = provider.requests()[0]
        .tools
        .iter()
        .map(|tool| (tool.name.clone(), tool.defer_loading))
        .collect::<Vec<_>>();
    assert_eq!(
        announced,
        [
            ("Read".to_string(), false),
            ("ToolSearch".to_string(), false),
            ("mcp__srv__kept".to_string(), true),
        ]
    );
    let results = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolResult { content, .. } => Some(content.text()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        results[0] == "No matching deferred tools found",
        "{results:?}"
    );
    assert!(
        results[1].contains("Unknown tool: mcp__srv__left"),
        "{results:?}"
    );
}

#[tokio::test]
async fn a_deferred_tool_allowed_without_the_search_is_announced_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_path_buf();
    let provider = ScriptedProvider::new(vec![text_reply("ok", 1, 1)]);
    let mut core = Harness::open(AgentConfig {
        tools: Arc::new(move || tools_with_two_deferred(&cwd)),
        allowed_tools: Some(vec!["Read".into(), "mcp__srv__kept".into()]),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("go").await;
    core.turn().await;

    let announced = provider.requests()[0]
        .tools
        .iter()
        .map(|tool| (tool.name.clone(), tool.defer_loading))
        .collect::<Vec<_>>();
    assert_eq!(
        announced,
        [
            ("Read".to_string(), false),
            ("mcp__srv__kept".to_string(), false)
        ]
    );
}

/// Hooks with a `SessionStart` hook that appends its `source` to `log`.
fn session_start_hooks(dir: &std::path::Path, log: &std::path::Path) -> tmrw_hooks::Hooks {
    let mut set = tmrw_hooks::HookSet::default();
    let command = format!("grep -o '\"source\":\"[a-z]*\"' >> {}", log.display());
    let settings =
        serde_json::json!({"hooks": {"SessionStart": [{"hooks": [{"command": command}]}]}});
    set.add_settings(
        tmrw_hooks::Origin::Settings(tmrw_policy::Source::User),
        &settings,
    );
    let env = tmrw_hooks::HookEnv {
        cwd: dir.to_path_buf(),
        project_dir: dir.to_path_buf(),
        spill_dir: dir.join("spill"),
        transcript: None,
        titles: None,
        env_file: None,
        mode: None,
        stop_continuations: tmrw_hooks::STOP_CONTINUATIONS,
        judge: None,
        mcp: None,
        observer: None,
        network: None,
    };
    let conditions = tmrw_policy::Policy::new(tmrw_policy::Mode::Default, dir, None);
    tmrw_hooks::Hooks::new(set, env, conditions)
}

#[tokio::test]
async fn session_start_fires_on_a_real_opening_and_not_when_the_core_reopens_a_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("sources");
    let provider = ScriptedProvider::new(vec![text_reply("one", 1, 1), text_reply("two", 1, 1)]);
    let hooks = session_start_hooks(dir.path(), &log);

    let core = Core::new(config(provider.clone(), dir.path())).with_hooks(hooks.clone());
    let mut started = Harness::resume(
        &core
            .clone()
            .with_session_start(tmrw_core::SessionStart::Startup),
        sid(),
        Vec::new(),
    );
    started.prompt("hi").await;
    started.turn().await;
    // `/model`: the same conversation on another core, without a start.
    let history = vec![
        Message {
            role: Role::User,
            content: vec![ContentBlock::text("hi")],
        },
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::text("one")],
        },
    ];
    let mut reopened = Harness::resume(&core, sid(), history);
    reopened.prompt("again").await;
    reopened.turn().await;

    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "\"source\":\"startup\"\n"
    );
}

#[tokio::test]
async fn an_async_rewake_hook_that_exits_2_wakes_the_idle_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut set = tmrw_hooks::HookSet::default();
    let settings = serde_json::json!({"hooks": {"UserPromptSubmit": [{"hooks": [
        {"command": "sleep 0.3; echo 'the build broke' >&2; exit 2", "asyncRewake": true}
    ]}]}});
    set.add_settings(
        tmrw_hooks::Origin::Settings(tmrw_policy::Source::User),
        &settings,
    );
    let env = tmrw_hooks::HookEnv {
        cwd: dir.path().to_path_buf(),
        project_dir: dir.path().to_path_buf(),
        spill_dir: dir.path().join("spill"),
        transcript: None,
        titles: None,
        env_file: None,
        mode: None,
        stop_continuations: tmrw_hooks::STOP_CONTINUATIONS,
        judge: None,
        mcp: None,
        observer: None,
        network: None,
    };
    let hooks = tmrw_hooks::Hooks::new(
        set,
        env,
        tmrw_policy::Policy::new(tmrw_policy::Mode::Default, dir.path(), None),
    );
    let provider = ScriptedProvider::new(vec![text_reply("one", 1, 1), text_reply("on it", 1, 1)]);
    let core = Core::new(config(provider.clone(), dir.path())).with_hooks(hooks);
    let mut session = Harness::resume(&core, sid(), Vec::new());

    session.prompt("build it").await;
    session.turn().await;
    // No prompt: the hook wakes the session, which answers.
    let woken = session.turn().await;

    assert!(
        matches!(woken.last(), Some(Event::TurnEnd { .. })),
        "{woken:?}"
    );
    let last = sent(&provider.requests()[1]).pop().unwrap();
    assert_eq!(
        last.content,
        [ContentBlock::text(
            "<system-reminder>\nUserPromptSubmit hook: the build broke\n</system-reminder>"
        )]
    );
}

#[tokio::test]
async fn a_turn_ends_while_a_monitor_runs_and_its_event_starts_a_turn_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let background = tmrw_tools::Background::new();
    background.wake_between_turns();
    let shells = tmrw_tools::Shells::announced(dir.path().join("tasks"), background.clone());
    let cwd = dir.path().to_path_buf();
    let tools: tmrw_core::ToolFactory = {
        let (background, shells) = (background.clone(), shells.clone());
        Arc::new(move || {
            let mut tools = ToolRegistry::core(&cwd);
            tools.register(tmrw_tools::Monitor::new(
                tmrw_tools::Bash::new(cwd.clone()),
                shells.clone(),
            ));
            tools.set_background(background.clone());
            tools
        })
    };
    let watch = json!({
        "command": "sleep 1; echo hit; exec sleep 30",
        "description": "probe",
        "timeout_ms": 60000
    });
    let provider = ScriptedProvider::new(vec![
        tool_reply("toolu_1", "Monitor", watch, usage(10, 2)),
        text_reply("Watching.", 10, 2),
        text_reply("It hit.", 10, 2),
    ]);
    let mut core = Harness::open(AgentConfig {
        tools,
        ..config(provider.clone(), dir.path())
    });

    core.prompt("watch it").await;
    let first = core.turn().await;
    assert!(
        matches!(first.last(), Some(Event::TurnEnd { .. })),
        "{first:?}"
    );
    assert_eq!(
        provider.requests().len(),
        2,
        "the turn ended before the event"
    );

    let woken = core.turn().await;
    assert!(
        woken
            .iter()
            .any(|event| matches!(event, Event::BackgroundResult { content, .. } if content.text() == "hit")),
        "{woken:?}"
    );
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    let last = sent(&requests[2]).pop().unwrap();
    assert_eq!(last.role, Role::User);
    let ContentBlock::Text { text, .. } = &last.content[0] else {
        panic!("{last:?}");
    };
    assert!(text.contains("<event>hit</event>"), "{text}");
    shells.kill_all();
}

#[tokio::test]
async fn a_hunk_the_person_takes_back_is_told_to_the_model_with_the_next_prompt() {
    let project = tempfile::tempdir().unwrap();
    let shadow = tempfile::tempdir().unwrap();
    let file = project.path().join("f.txt");
    std::fs::write(&file, "before\n").unwrap();
    let checkpoints = Arc::new(tmrw_tools::Checkpoints::new(
        tmrw_tools::ShadowRepo::for_project(shadow.path(), project.path()),
        "s",
    ));
    let provider = ScriptedProvider::new(vec![text_reply("one", 1, 1), text_reply("two", 1, 1)]);
    let core =
        Core::new(config(provider.clone(), project.path())).with_checkpoints(checkpoints.clone());
    let mut core = Harness::resume(&core, sid(), Vec::new());

    core.prompt("first").await;
    core.turn().await;
    // What the tools of the turn would have done.
    checkpoints.before_mutation();
    std::fs::write(&file, "after\n").unwrap();
    core.commands
        .send(Command::Revert {
            path: "f.txt".into(),
            hunk: None,
            snapshot: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        core.next().await,
        Event::Review { review: Ok(_), .. }
    ));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "before\n");
    core.prompt("second").await;
    core.turn().await;

    let told = |request: &Request| {
        sent(request).iter().flat_map(|message| &message.content).any(|block| {
            matches!(block, ContentBlock::Text { text, .. } if text.contains("The user took back every change of f.txt"))
        })
    };
    let requests = provider.requests();
    assert!(!told(&requests[0]));
    assert!(told(&requests[1]), "{:?}", sent(&requests[1]));
}

/// What a forked skill was given and who called it.
type Forked = (String, String, String, tmrw_tools::Steering, String, u32);

/// Runs the forked skills: records what it was given and who called, asks the person once, and
/// reports.
#[derive(Default)]
struct FakeForker {
    seen: Mutex<Vec<Forked>>,
}

impl tmrw_tools::Forker for FakeForker {
    fn fork(
        &self,
        agent: &str,
        description: &str,
        prompt: String,
        steering: tmrw_tools::Steering,
    ) -> BoxFuture<'_, Result<String, String>> {
        let (agent, description) = (agent.to_owned(), description.to_owned());
        Box::pin(async move {
            let caller = tmrw_tools::CALLER.with(Clone::clone);
            self.seen.lock().unwrap().push((
                agent,
                description,
                prompt,
                steering,
                caller.session.to_string(),
                caller.depth,
            ));
            let question = Question {
                tool: "Read".into(),
                agent: Some("Explore".into()),
                topic: tmrw_core::Topic::Call {
                    summary: "secret.txt".into(),
                    reason: "needs approval".into(),
                    rule: None,
                    caution: None,
                },
            };
            match ask_user(question).await {
                Some(Answer::Allow) => Ok("Three modules.".into()),
                answer => Err(format!("not allowed: {answer:?}")),
            }
        })
    }

    fn subtask(&self, _task: String) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async { Err("no subtask here".into()) })
    }
}

/// The texts of the messages of `request`, in order.
fn texts_of(request: &Request) -> Vec<String> {
    sent(request)
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn forked_skill() -> tmrw_core::ForkedSkill {
    tmrw_core::ForkedSkill {
        typed: "/survey src".into(),
        agent: "Explore".into(),
        prompt: "Survey src.".into(),
        steering: tmrw_tools::Steering {
            effort: Some(Effort::Low),
            model: Some("opus".into()),
        },
    }
}

#[tokio::test]
async fn a_typed_skill_in_context_fork_runs_in_its_agent_and_its_report_follows_the_prompt() {
    let provider = ScriptedProvider::new(vec![text_reply("Noted.", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(FakeForker::default());
    let forker: Arc<dyn tmrw_tools::Forker> = fake.clone();
    let core = Core::new(config(provider.clone(), dir.path())).with_forker(Arc::downgrade(&forker));
    let mut session = Harness::resume(&core, sid(), Vec::new());

    session
        .commands
        .send(Command::Fork {
            skill: forked_skill(),
            queued: false,
        })
        .await
        .unwrap();

    assert!(matches!(
        session.next_any().await,
        Event::TurnStarted { .. }
    ));
    // The agent asks the person through the session.
    let (id, question) = session.request().await;
    assert_eq!(question.agent.as_deref(), Some("Explore"));
    session.reply(&id, Answer::Allow).await;
    assert_eq!(
        session.next().await,
        Event::SkillForked {
            session_id: sid(),
            report: "Three modules.".into(),
            is_error: false,
        }
    );
    // The model was not asked; it reads the command and the report with the next prompt.
    assert!(provider.requests().is_empty());
    session.prompt("thanks").await;
    session.turn().await;
    assert_eq!(
        texts_of(&provider.requests()[0]),
        [
            "/survey src",
            "<local-command-stdout>Three modules.</local-command-stdout>",
            "thanks"
        ]
    );
    // The agent got the instructions, the steering of the skill and the typed command as its
    // description, called by the conversation itself.
    let skill = forked_skill();
    assert_eq!(
        *fake.seen.lock().unwrap(),
        [(
            skill.agent,
            skill.typed,
            skill.prompt,
            skill.steering,
            "s1".to_owned(),
            0
        )]
    );
}

#[tokio::test]
async fn a_typed_skill_in_context_fork_without_an_agent_fails_as_claude_code_does() {
    let provider = ScriptedProvider::new(vec![text_reply("Noted.", 1, 1)]);
    let dir = tempfile::tempdir().unwrap();
    let mut session = Harness::start(provider.clone(), dir.path(), None);

    session
        .commands
        .send(Command::Fork {
            skill: forked_skill(),
            queued: true,
        })
        .await
        .unwrap();

    assert_eq!(
        session.next().await,
        Event::Delivered {
            session_id: sid(),
            text: "/survey src".into(),
            delivery: Delivery::Turn,
        }
    );
    assert_eq!(
        session.next().await,
        Event::SkillForked {
            session_id: sid(),
            report: "No agent available for forked execution".into(),
            is_error: true,
        }
    );
    session.prompt("so?").await;
    session.turn().await;
    assert_eq!(
        texts_of(&provider.requests()[0]),
        [
            "/survey src",
            "<local-command-stderr>No agent available for forked execution</local-command-stderr>",
            "so?"
        ]
    );
}

/// Answers after `ms` milliseconds, alongside the other calls of its message.
struct Nap;

impl Tool for Nap {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Nap".into(),
            description: String::new(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(input["ms"].as_u64().unwrap_or(0))).await;
            Ok("slept".into())
        })
    }
}

/// The latency of a queued prompt: from its enqueueing to its delivery into the turn.
#[tokio::test]
async fn a_queued_prompt_steers_the_turn_once_the_first_call_of_a_batch_ends() {
    let dir = tempfile::tempdir().unwrap();
    let nap = |id: &str, ms: u64| ContentBlock::ToolUse {
        id: id.into(),
        name: "Nap".into(),
        input: json!({ "ms": ms }),
    };
    let provider = ScriptedProvider::new(vec![
        vec![Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: vec![nap("short", 100), nap("long", 1500)],
            },
            usage: usage(1, 1),
            stop_reason: StopReason::ToolUse,
        })],
        text_reply("done", 1, 1),
    ]);
    let mut core = Harness::open(AgentConfig {
        tools: Arc::new(|| {
            let mut tools = ToolRegistry::new();
            tools.register(Nap);
            tools
        }),
        ..config(provider.clone(), dir.path())
    });

    core.prompt("go").await;
    while !matches!(core.next().await, Event::ToolCall { id, .. } if id == "long") {}
    let enqueued = std::time::Instant::now();
    core.commands
        .send(Command::Enqueue {
            text: "also this".into(),
            images: Vec::new(),
            after_turn: false,
            prepared: None,
            now: false,
        })
        .await
        .unwrap();
    while !matches!(core.next().await, Event::Delivered { .. }) {}
    let latency = enqueued.elapsed();
    eprintln!("queued prompt latency: {latency:?}");
    assert!(latency < Duration::from_millis(1000), "{latency:?}");

    core.turn().await;
    let history = sent(&provider.requests()[1]);
    let results = &history[2].content;
    assert!(
        matches!(&results[..], [
        ContentBlock::ToolResult { tool_use_id: a, .. },
        ContentBlock::ToolResult { tool_use_id: b, .. },
        ContentBlock::Text { text, .. },
    ] if a == "short" && b == "long" && text.contains("also this")),
        "{results:?}"
    );
}

/// A prompt queued while the model writes its answer joins the turn once the text ends, without
/// a turn of its own.
#[tokio::test]
async fn a_prompt_queued_during_a_streamed_answer_continues_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (gate, opened) = tokio::sync::oneshot::channel::<()>();
    let opened = Arc::new(Mutex::new(Some(opened)));
    let streamed = Arc::new(GatedProvider {
        gate: opened,
        then: ScriptedProvider::new(vec![text_reply("and this too", 1, 1)]),
    });
    let mut core = Harness::open(config(streamed.clone(), dir.path()));

    core.prompt("go").await;
    while !matches!(core.next().await, Event::TextDelta { .. }) {}
    core.commands
        .send(Command::Enqueue {
            text: "also this".into(),
            images: Vec::new(),
            after_turn: false,
            prepared: None,
            now: false,
        })
        .await
        .unwrap();
    while !matches!(core.next().await, Event::Queue { prompts, .. } if !prompts.is_empty()) {}
    gate.send(()).unwrap();
    let events = core.turn().await;

    assert!(
        events.iter().any(|event| matches!(event,
            Event::Delivered { delivery: Delivery::Steered, text, .. } if text == "also this")),
        "{events:?}"
    );
    assert_eq!(streamed.then.requests().len(), 1, "one turn, two calls");
}

/// Streams a first answer that ends only once `gate` opens, then replays `then`.
struct GatedProvider {
    gate: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
    then: Arc<ScriptedProvider>,
}

impl Provider for GatedProvider {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let Some(gate) = self.gate.lock().unwrap().take() else {
            return self.then.stream(request);
        };
        let [delta, done] = <[_; 2]>::try_from(text_reply("first", 1, 1)).ok().unwrap();
        futures::stream::iter([delta])
            .chain(futures::stream::once(async move {
                gate.await.ok();
                done
            }))
            .boxed()
    }
}
