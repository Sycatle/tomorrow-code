//! A long conversation stays inside the window of its model (ADR 0007): the old tool outputs are
//! masked, the conversation is compacted at the threshold or on demand, the journal keeps every
//! message whole, and a resume rebuilds what the model last saw.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tmrw_context::PriceOverride;
use tmrw_core::{
    Action, AgentConfig, Autocompact, Command, CompactTrigger, ContextChange, ContextEdit,
    ContextPolicy, Core, Decision, Event, Journal, JournaledEdit, JournaledMessage, Reason,
    ResumedHistory, SessionId,
};
use tmrw_provider::{
    AccountSwitch, CacheMode, CacheTurn, Capabilities, Compacted, Compaction, ContentBlock,
    ErrorKind, Feature, Message, MissCause, Provider, ProviderError, Request, Role, SharedMessage,
    StopReason, StreamEvent, ToolSpec, Usage,
};
use tmrw_tools::{Tool, ToolRegistry};
use tokio::sync::mpsc;

/// The window of the simulated model, in tokens. The compaction is forced at 90 % of it less the
/// reply, the masking pays past five eighths of that (the quality zone).
const WINDOW: u64 = 8_000;
/// The bytes of the output of each call of the tool.
const OUTPUT: usize = 3_000;

/// A model that calls the `Dump` tool on every prompt, answers once it has the result, writes a
/// summary when asked for one, and counts its input like an API would.
struct Simulated {
    window: u64,
    requests: Mutex<Vec<Request>>,
    /// The tokens of each request, as the usage it reports.
    tokens: Mutex<Vec<u64>>,
    calls: AtomicUsize,
    /// What the model answers to a request for a summary.
    summaries: Mutex<Summaries>,
    /// Whether the usage of a call says how many tokens it held, as a provider that counts does.
    reports_usage: AtomicBool,
    /// A model that signs its reasoning, as the Anthropic ones that preserve it: what each of its
    /// blocks was written on, by signature. `None` for a model that writes none.
    signed: Option<Mutex<HashMap<String, Vec<String>>>>,
    /// How the model compacts on its own side, as the OpenAI ones do.
    server: Server,
    /// The context management of the Anthropic API, where the provider declares it.
    anthropic: Option<Anthropic>,
}

/// What the simulated Anthropic API does of the clearing and of the compaction at a threshold
/// that a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anthropic {
    /// It takes them.
    Accepts,
    /// It refuses their betas and answers the request without them, saying so.
    Declines,
}

/// What the simulated provider does of the compaction of the Responses API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Server {
    /// None: the provider declares no compaction of its own.
    None,
    /// It compacts once the request holds the tokens it was asked for, at an order, or at the
    /// endpoint; its items replace the conversation.
    Compacts,
    /// It compacts at an order or at the endpoint, and lets the threshold go unserved.
    OnOrder,
    /// It declares the compaction, leaves the threshold unserved and refuses the order to compact
    /// and the endpoint.
    Declines,
}

/// How the simulated model answers when asked for a summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Summaries {
    Written,
    /// The call fails.
    Fail,
    /// The call never answers.
    Hang,
    /// The reply stops at `max_tokens`, inside the tag.
    CutShort,
    /// Cut short, unless the request asks for a shorter summary.
    CutShortOnce,
}

impl Simulated {
    fn new(window: u64) -> Arc<Self> {
        Arc::new(Self {
            window,
            requests: Mutex::default(),
            tokens: Mutex::default(),
            calls: AtomicUsize::new(0),
            summaries: Mutex::new(Summaries::Written),
            reports_usage: AtomicBool::new(true),
            signed: None,
            server: Server::None,
            anthropic: None,
        })
    }

    /// A model that signs its reasoning behind the context management of the Anthropic API.
    fn managed(window: u64, anthropic: Anthropic) -> Arc<Self> {
        let mut model =
            Arc::into_inner(Self::reasoning(window)).expect("a new provider is not shared");
        model.anthropic = Some(anthropic);
        Arc::new(model)
    }

    /// A model of OpenAI, which writes its reasoning at each call and compacts as `server` says.
    fn openai(window: u64, server: Server) -> Arc<Self> {
        let mut model = Arc::into_inner(Self::new(window)).expect("a new provider is not shared");
        model.server = server;
        Arc::new(model)
    }

    /// A model that signs its reasoning, and that the API refuses a request to when a message
    /// before a block it holds is not the one the block was written after.
    fn reasoning(window: u64) -> Arc<Self> {
        let mut model = Arc::into_inner(Self::new(window)).expect("a new provider is not shared");
        model.signed = Some(Mutex::default());
        Arc::new(model)
    }

    /// The API's check of the signed blocks of a request.
    fn check_prefix(&self, request: &Request) -> Result<(), ProviderError> {
        let Some(signed) = &self.signed else {
            return Ok(());
        };
        let signed = signed.lock().unwrap();
        let sent = prefixes(request);
        for (at, message) in request.messages.messages().iter().enumerate() {
            for block in &message.message().content {
                if let ContentBlock::Thinking { signature, .. } = block
                    && signed.get(signature) != Some(&sent[..at].to_vec())
                {
                    return Err(ProviderError {
                        kind: ErrorKind::InvalidRequest,
                        message: "400: the thinking blocks do not match the prefix".into(),
                    });
                }
            }
        }
        Ok(())
    }

    fn summaries(&self, summaries: Summaries) {
        *self.summaries.lock().unwrap() = summaries;
    }

    fn summary_requests(&self) -> usize {
        self.requests()
            .iter()
            .filter(|request| asks_for_a_summary(request))
            .count()
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn tokens(&self) -> Vec<u64> {
        self.tokens.lock().unwrap().clone()
    }
}

/// The messages of a request, each as the bytes the API would hash.
fn prefixes(request: &Request) -> Vec<String> {
    request
        .messages
        .messages()
        .iter()
        .map(|message| format!("{:?}:{}", message.role(), message.content_json()))
        .collect()
}

/// An item of the compaction of the provider, as its adapter hands it to the core.
fn item(n: usize) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: String::new(),
        signature: format!("openai-compaction:{n}"),
    }
}

fn reasoning_of(n: usize) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: String::new(),
        signature: format!("openai-reasoning:{n}"),
    }
}

fn asks_for_a_summary(request: &Request) -> bool {
    request
        .messages
        .last()
        .is_some_and(|last| last.content_json().contains("Primary Request and Intent"))
}

fn ends_on_a_result(request: &Request) -> bool {
    request.messages.last().is_some_and(|last| {
        last.role() == Role::User && last.content_json().contains("\"type\":\"tool_result\"")
    })
}

impl Provider for Simulated {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let bytes = request.system.len()
            + request
                .messages
                .messages()
                .iter()
                .map(|message| message.content_json().len())
                .sum::<usize>();
        let input_tokens = bytes as u64 / 4;
        let n = self.calls.fetch_add(1, Ordering::Relaxed);
        let summary = *self.summaries.lock().unwrap();
        let asked = asks_for_a_summary(&request);
        self.tokens.lock().unwrap().push(input_tokens);
        self.requests.lock().unwrap().push(request.clone());
        if let Err(error) = self.check_prefix(&request) {
            return futures::stream::iter([Err(error)]).boxed();
        }
        let ordered = request.compaction == Compaction::Trigger;
        if ordered && !self.compacts_on_order() {
            return futures::stream::iter([Err(self.refusal())]).boxed();
        }
        if asked && summary == Summaries::Fail {
            let error = ProviderError {
                kind: ErrorKind::Server,
                message: "the summary failed".into(),
            };
            return futures::stream::iter([Err(error)]).boxed();
        }
        if asked && summary == Summaries::Hang {
            return futures::stream::pending().boxed();
        }
        let (content, stop_reason) = if ordered {
            (item(n), StopReason::EndTurn)
        } else if asked
            && (summary == Summaries::CutShort
                || (summary == Summaries::CutShortOnce
                    && !told(&request).contains("previous summary was cut short")))
        {
            let text = "<analysis>thinking</analysis><summary>1. Primary Request and".to_owned();
            (ContentBlock::text(text), StopReason::MaxTokens)
        } else if asked {
            let text = format!("<analysis>thinking</analysis><summary>summary {n}</summary>");
            (ContentBlock::text(text), StopReason::EndTurn)
        } else if ends_on_a_result(&request) {
            let text = format!("answer {n}");
            (ContentBlock::text(text), StopReason::EndTurn)
        } else {
            let call = ContentBlock::ToolUse {
                id: format!("toolu_{n}"),
                name: "Dump".into(),
                input: json!({ "n": n }),
            };
            (call, StopReason::ToolUse)
        };
        let usage = match self.reports_usage.load(Ordering::Relaxed) {
            true => Usage {
                input_tokens,
                output_tokens: 10,
                ..Usage::default()
            },
            false => Usage::default(),
        };
        let mut blocks = vec![content];
        if self.server != Server::None && !asked && !ordered {
            blocks.insert(0, reasoning_of(n));
            // Over the threshold it was given, the provider compacts ahead of what it says.
            if self.server == Server::Compacts
                && matches!(request.compaction, Compaction::Threshold(at) if input_tokens >= at)
            {
                blocks.insert(0, item(n));
            }
        }
        if let (Some(signed), false) = (&self.signed, asked) {
            let signature = format!("signature {n}");
            signed
                .lock()
                .unwrap()
                .insert(signature.clone(), prefixes(&request));
            blocks.insert(
                0,
                ContentBlock::Thinking {
                    thinking: String::new(),
                    signature,
                },
            );
        }
        let mut events = Vec::new();
        if self.anthropic == Some(Anthropic::Declines) {
            if matches!(request.compaction, Compaction::Threshold(_)) {
                events.push(Ok(StreamEvent::Declined {
                    feature: Feature::Compaction,
                }));
            }
            if !request.clearing.is_empty() {
                events.push(Ok(StreamEvent::Declined {
                    feature: Feature::Clearing,
                }));
            }
        }
        events.push(Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: blocks,
            },
            usage,
            stop_reason,
        }));
        futures::stream::iter(events).boxed()
    }

    fn compact(&self, request: Request) -> BoxFuture<'static, Result<Compacted, ProviderError>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.requests.lock().unwrap().push(request);
        let reply = match self.compacts_on_order() {
            true => Ok(Compacted {
                blocks: vec![item(0)],
                usage: Usage {
                    input_tokens: 100,
                    output_tokens: 10,
                    ..Usage::default()
                },
            }),
            false => Err(self.refusal()),
        };
        Box::pin(async move { reply })
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            max_context: self.window,
            server_compaction: self.server != Server::None,
            threshold_compaction: self.anthropic.is_some(),
            server_clearing: self.anthropic.is_some(),
            cache: CacheMode::Breakpoints,
            ..Capabilities::default()
        }
    }
}

impl Simulated {
    fn compacts_on_order(&self) -> bool {
        matches!(self.server, Server::Compacts | Server::OnOrder)
    }

    /// What a provider that refuses the compaction answers.
    fn refusal(&self) -> ProviderError {
        ProviderError {
            kind: ErrorKind::InvalidRequest,
            message: "the endpoint refused the server compaction".into(),
        }
    }
}

struct Dump;

impl Tool for Dump {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Dump".into(),
            description: String::new(),
            input_schema: json!({ "type": "object" }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let head = format!("output {} ", input["n"]);
            Ok(format!("{head}{}", "x".repeat(OUTPUT - head.len())))
        })
    }
}

/// The messages and the edits the core wrote, in order, as a journal holds them.
#[derive(Default)]
struct RecordingJournal {
    messages: Mutex<Vec<SharedMessage>>,
    edits: Mutex<Vec<JournaledEdit>>,
    decisions: Mutex<Vec<Decision>>,
    cache_turns: Mutex<Vec<CacheTurn>>,
}

impl RecordingJournal {
    /// What the cost model decided, in order: the number a decision has is its place, from one.
    fn decisions(&self) -> Vec<Decision> {
        self.decisions.lock().unwrap().clone()
    }

    fn cache_turns(&self) -> Vec<CacheTurn> {
        self.cache_turns.lock().unwrap().clone()
    }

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

    fn edits(&self) -> Vec<JournaledEdit> {
        self.edits.lock().unwrap().clone()
    }

    fn parsed_edits(&self) -> Vec<ContextEdit> {
        self.edits()
            .iter()
            .map(|edit| serde_json::from_str(&edit.json).unwrap())
            .collect()
    }
}

impl Journal for RecordingJournal {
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

    fn edit(&self, _: &SessionId, edit: &ContextEdit) -> BoxFuture<'static, ()> {
        let after_messages = self.messages.lock().unwrap().len();
        self.edits.lock().unwrap().push(JournaledEdit {
            after_messages,
            json: serde_json::to_string(edit).unwrap(),
        });
        Box::pin(async {})
    }

    fn decision(&self, _: &SessionId, decision: &Decision) -> BoxFuture<'static, Option<u64>> {
        let mut decisions = self.decisions.lock().unwrap();
        decisions.push(decision.clone());
        let id = decisions.len() as u64;
        Box::pin(async move { Some(id) })
    }

    fn cache_turn(&self, _: &SessionId, turn: &CacheTurn) -> BoxFuture<'static, ()> {
        self.cache_turns.lock().unwrap().push(*turn);
        Box::pin(async {})
    }
}

fn sid() -> SessionId {
    SessionId("long".into())
}

fn core(provider: Arc<Simulated>, journal: Arc<RecordingJournal>) -> Core {
    core_on("test-model", provider, journal)
}

/// A model behind a cache that costs nothing to break: a rewrite that frees tokens pays as soon
/// as the context is past the quality zone, which is what these tests look at.
fn core_on(model: &str, provider: Arc<Simulated>, journal: Arc<RecordingJournal>) -> Core {
    core_with(
        model,
        ContextPolicy {
            prices: PriceOverride {
                read: Some(1.0),
                write: Some(1.0),
                output: Some(4.0),
                ttl: None,
            },
            ..ContextPolicy::default()
        },
        provider,
        journal,
    )
}

fn core_with(
    model: &str,
    policy: ContextPolicy,
    provider: Arc<Simulated>,
    journal: Arc<RecordingJournal>,
) -> Core {
    opened_with(model, policy, provider, journal, None)
}

/// [`core_with`], the conversations opening with `context`.
fn opened_with(
    model: &str,
    policy: ContextPolicy,
    provider: Arc<Simulated>,
    journal: Arc<RecordingJournal>,
    context: Option<String>,
) -> Core {
    Core::new(AgentConfig {
        provider,
        tools: Arc::new(|| {
            let mut tools = ToolRegistry::new();
            tools.register(Dump);
            tools
        }),
        model: model.into(),
        system: "test system".into(),
        context,
        allowed_tools: None,
        effort: None,
        journal: Some(journal),
        max_turns: None,
    })
    .with_context(policy)
}

struct Harness {
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event>,
}

impl Harness {
    fn open(core: &Core, history: ResumedHistory) -> Self {
        let (commands, events) = core.open(sid(), history);
        Self { commands, events }
    }

    async fn send(&self, command: Command) {
        self.commands.send(command).await.unwrap();
    }

    async fn next(&mut self) -> Event {
        tokio::time::timeout(Duration::from_secs(10), self.events.recv())
            .await
            .expect("no event within 10 s")
            .expect("event channel closed")
    }

    /// The events of a prompt, up to the one that closes the turn.
    async fn turn(&mut self, prompt: &str) -> Vec<Event> {
        self.send(Command::Prompt {
            text: prompt.into(),
            images: Vec::new(),
        })
        .await;
        let mut events = Vec::new();
        loop {
            let event = self.next().await;
            let closes = matches!(event, Event::TurnEnd { .. } | Event::Error { .. });
            events.push(event);
            if closes {
                return events;
            }
        }
    }

    /// Like [`Harness::turn`], for a model that hangs on the summary: the events of the prompt up
    /// to the end of the turn, or up to the moment the model is asked for a summary and never
    /// answers (`None`).
    async fn turn_until_summary(
        &mut self,
        provider: &Simulated,
        prompt: &str,
    ) -> Option<Vec<Event>> {
        self.send(Command::Prompt {
            text: prompt.into(),
            images: Vec::new(),
        })
        .await;
        let mut events = Vec::new();
        loop {
            if provider.summary_requests() > 0 {
                return None;
            }
            let Ok(event) =
                tokio::time::timeout(Duration::from_millis(5), self.events.recv()).await
            else {
                continue;
            };
            let event = event.expect("event channel closed");
            let closes = matches!(event, Event::TurnEnd { .. } | Event::Error { .. });
            events.push(event);
            if closes {
                return Some(events);
            }
        }
    }

    /// The event a `Command::Compact` ends on.
    async fn compact(&mut self, instructions: Option<&str>) -> Event {
        self.send(Command::Compact {
            instructions: instructions.map(str::to_owned),
        })
        .await;
        loop {
            let event = self.next().await;
            if matches!(event, Event::Compacted { .. } | Event::Error { .. }) {
                return event;
            }
        }
    }
}

fn compactions(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Event::Compacted { .. }))
        .count()
}

fn text_of(message: &SharedMessage) -> String {
    message
        .message()
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.clone()),
            ContentBlock::ToolResult { content, .. } => Some(content.text()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_two_hundred_turn_session_stays_under_the_window_and_resumes_the_same() {
    let provider = Simulated::new(WINDOW);
    let journal = Arc::new(RecordingJournal::default());
    let core = core(provider.clone(), journal.clone());
    let mut live = Harness::open(&core, ResumedHistory::default());

    // Past 200 turns, up to the turn that ends on a compaction: the conversation is small there,
    // so that a resume decides nothing more than the live session did.
    let (mut turns, mut compacted, mut mid_turn) = (0, 0, 0);
    loop {
        turns += 1;
        let events = live.turn(&format!("prompt {turns}")).await;
        assert!(
            matches!(events.last(), Some(Event::TurnEnd { .. })),
            "turn {turns}: {:?}",
            events.last()
        );
        let now = compactions(&events);
        compacted += now;
        // The simulated model calls its tool again when the summary is all it has to go on.
        if let Some(at) = events
            .iter()
            .position(|event| matches!(event, Event::Compacted { .. }))
            && events[..at]
                .iter()
                .any(|event| matches!(event, Event::ToolResult { .. }))
        {
            mid_turn += 1;
        }
        if turns >= 200 && now > 0 {
            break;
        }
        assert!(turns < 400, "no compaction after {turns} turns");
    }

    // Every request, the summaries included, fits the window.
    let requests = provider.requests();
    assert!(
        provider.tokens().iter().all(|tokens| *tokens < WINDOW),
        "the largest request is {} tokens",
        provider.tokens().iter().max().unwrap()
    );
    let asked = requests.iter().filter(|r| asks_for_a_summary(r)).count();
    assert_eq!(asked, compacted, "one summary request per compaction");
    assert!(compacted >= 3, "{compacted} compactions");

    // The journal holds every message, whole: four a turn, and the call and result more of the
    // turns that compacted in the middle. None of them is a stub.
    let rows = journal.rows();
    assert_eq!(rows.len(), turns * 4 + mid_turn * 2);
    assert!(
        rows.iter()
            .all(|row| !row.json.contains("masked to save context"))
    );
    assert!(
        rows[2]
            .json
            .contains(&format!("output 0 x{}", "x".repeat(OUTPUT - 20))),
        "the first output is whole in the journal"
    );

    // The model saw stubs that name the call, and the journal still holds what they stand for.
    let stub = requests
        .iter()
        .flat_map(|request| request.messages.messages())
        .map(|message| text_of(&message))
        .find(|text| text.contains("masked to save context"))
        .expect("an output was masked");
    assert!(stub.contains("Dump") && stub.contains("toolu_"), "{stub}");
    let edits = journal.parsed_edits();
    assert!(
        edits
            .iter()
            .any(|edit| matches!(edit, ContextEdit::Mask { .. }))
    );
    assert_eq!(
        edits
            .iter()
            .filter(|edit| matches!(
                edit,
                ContextEdit::Compact {
                    trigger: CompactTrigger::Auto,
                    ..
                }
            ))
            .count(),
        compacted
    );

    // A resume from the journal sends what the live session sends next.
    let resumed_provider = Simulated::new(WINDOW);
    let resumed_core = self::core(
        resumed_provider.clone(),
        Arc::new(RecordingJournal::default()),
    );
    let history = ResumedHistory::replay(&sid(), rows, journal.edits()).unwrap();
    let mut resumed = Harness::open(&resumed_core, history);
    live.turn("after").await;
    resumed.turn("after").await;
    assert_eq!(
        resumed_provider.requests()[0].messages,
        provider.requests()[requests.len()].messages,
        "the first request after the resume"
    );
}

#[tokio::test]
async fn a_manual_compaction_follows_the_instructions_and_keeps_the_recent_turns() {
    let provider = Simulated::new(200_000);
    let journal = Arc::new(RecordingJournal::default());
    let core = core(provider.clone(), journal.clone());
    let mut session = Harness::open(&core, ResumedHistory::default());
    for turn in 1..=4 {
        session.turn(&format!("prompt {turn}")).await;
    }

    let event = session.compact(Some("keep the file names")).await;
    let Event::Compacted {
        trigger,
        tokens_before,
        tokens_after,
        usage,
        ..
    } = event
    else {
        panic!("{event:?}");
    };
    assert_eq!(trigger, CompactTrigger::Manual);
    assert!(
        tokens_after < tokens_before,
        "{tokens_after} < {tokens_before}"
    );
    assert!(usage.input_tokens > 0);

    // The request is the conversation as it was, then the ask with the instructions.
    let requests = provider.requests();
    let ask = requests.last().unwrap();
    assert!(asks_for_a_summary(ask));
    let last = text_of(ask.messages.last().unwrap());
    assert!(last.ends_with("Additional instructions for this summary:\nkeep the file names"));
    assert!(
        last.contains("stay as they are"),
        "the recent turns are kept"
    );
    assert_eq!(requests[requests.len() - 2].cache_key, ask.cache_key);

    // The next request starts from the summary, then the two last turns.
    session.turn("next").await;
    let next = provider.requests().pop().unwrap();
    let sent = next.messages.messages();
    assert!(text_of(&sent[0]).contains("summary"));
    let all = sent.iter().map(text_of).collect::<Vec<_>>().join("\n");
    assert!(all.contains("prompt 3") && all.contains("prompt 4"));
    assert!(!all.contains("prompt 2"));

    let edits = journal.parsed_edits();
    assert!(matches!(
        edits.as_slice(),
        [ContextEdit::Compact {
            trigger: CompactTrigger::Manual,
            kept: 8,
            ..
        }]
    ));
    assert_eq!(journal.rows().len(), 4 * 4 + 4, "nothing was removed");
}

#[tokio::test]
async fn a_conversation_with_nothing_to_summarize_is_not_compacted() {
    let provider = Simulated::new(200_000);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    let Event::Error { message, .. } = session.compact(None).await else {
        panic!("an error was expected");
    };
    assert_eq!(message, "Not enough messages to compact");
    assert!(provider.requests().is_empty() && journal.edits().is_empty());
}

/// The text of the messages of a request, to say what the model was told.
fn told(request: &Request) -> String {
    request
        .messages
        .messages()
        .iter()
        .map(text_of)
        .collect::<Vec<_>>()
        .join("\n")
}

fn compaction_edits(journal: &RecordingJournal) -> usize {
    journal
        .parsed_edits()
        .iter()
        .filter(|edit| matches!(edit, ContextEdit::Compact { .. }))
        .count()
}

#[tokio::test]
async fn the_summary_request_replays_the_last_request_byte_for_byte_and_asks_after_it() {
    let provider = Simulated::new(200_000);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    for turn in 1..=3 {
        session.turn(&format!("prompt {turn}")).await;
    }
    session.compact(None).await;

    let requests = provider.requests();
    let (last, ask) = (&requests[requests.len() - 2], requests.last().unwrap());
    assert_eq!(ask.model, last.model);
    assert_eq!(*ask.system, *last.system);
    assert_eq!(
        serde_json::to_string(&*ask.tools).unwrap(),
        serde_json::to_string(&*last.tools).unwrap()
    );
    assert_eq!(ask.cache_key, last.cache_key);
    let (sent, asked) = (last.messages.messages(), ask.messages.messages());
    assert!(asked.len() > sent.len());
    for (at, message) in sent.iter().enumerate() {
        assert_eq!(
            message.content_json(),
            asked[at].content_json(),
            "message {at} of the prefix differs"
        );
        assert_eq!(message.role(), asked[at].role());
    }
}

#[tokio::test]
async fn an_automatic_compaction_in_the_middle_of_a_turn_bills_the_turn_and_goes_on() {
    let provider = Simulated::new(WINDOW);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );

    // The first turn whose compaction comes after a tool result: the model was working.
    for turn in 1..=200 {
        let events = session.turn(&format!("prompt {turn}")).await;
        let compacted = events
            .iter()
            .position(|event| matches!(event, Event::Compacted { .. }));
        let Some(compacted) = compacted else { continue };
        let result = events
            .iter()
            .position(|event| matches!(event, Event::ToolResult { .. }));
        if result.is_none_or(|result| result > compacted) {
            continue;
        }

        assert!(
            matches!(
                events.last(),
                Some(Event::TurnEnd {
                    stop_reason: StopReason::EndTurn,
                    ..
                })
            ),
            "the turn goes on from the summary: {:?}",
            events.last()
        );
        assert!(
            events[compacted..]
                .iter()
                .any(|event| matches!(event, Event::AssistantMessage { .. })),
            "the model answers after the compaction"
        );
        let billed = events
            .iter()
            .filter_map(|event| match event {
                Event::AssistantMessage { usage, .. } | Event::Compacted { usage, .. } => {
                    Some(*usage)
                }
                _ => None,
            })
            .fold(Usage::default(), |sum, usage| sum + usage);
        let Some(Event::TurnEnd { usage, .. }) = events.last() else {
            unreachable!()
        };
        assert_eq!(*usage, billed, "the TurnEnd counts the summary request");
        return;
    }
    panic!("no turn compacted after a tool result");
}

#[tokio::test]
async fn a_failed_summary_below_the_window_does_not_stop_the_session_and_is_not_retried_at_each_call()
 {
    // A batch (a tenth of the quality zone) is several turns of growth.
    const BIG: u64 = 100_000;
    let provider = Simulated::new(BIG);
    provider.summaries(Summaries::Fail);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );

    let (mut failures, mut turns_after, mut stopped) = (0, 0, None);
    for turn in 1..=600 {
        let events = session.turn(&format!("prompt {turn}")).await;
        failures += events
            .iter()
            .filter(|event| matches!(event, Event::CompactionFailed { .. }))
            .count();
        if let Some(Event::Error { message, .. }) = events.last() {
            stopped = Some(message.clone());
            break;
        }
        if failures > 0 {
            turns_after += 1;
        }
    }

    assert!(failures >= 1, "the failure was announced");
    assert!(turns_after >= 1, "the turn that announced it went on");
    assert_eq!(
        stopped.as_deref(),
        Some("the summary failed"),
        "only a conversation that no longer fits stops"
    );
    let attempts = provider.summary_requests();
    assert_eq!(
        attempts,
        failures + 1,
        "one request per announcement, and the last"
    );
    assert!(
        attempts <= turns_after / 4 + 2,
        "{attempts} attempts in {turns_after} turns"
    );
    assert_eq!(compaction_edits(&journal), 0);

    // The session is not stuck: the next prompt tries again, and gets its summary.
    provider.summaries(Summaries::Written);
    let events = session.turn("again").await;
    assert_eq!(compactions(&events), 1);
    assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));
    assert_eq!(compaction_edits(&journal), 1);
}

#[tokio::test]
async fn a_summary_that_runs_out_of_room_has_a_last_try_asked_shorter_on_the_same_prefix() {
    let provider = Simulated::new(200_000);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    session.turn("prompt 1").await;
    session.turn("prompt 2").await;

    provider.summaries(Summaries::CutShortOnce);
    let event = session.compact(None).await;
    assert!(matches!(event, Event::Compacted { .. }), "{event:?}");
    assert_eq!(provider.summary_requests(), 2);
    let requests = provider.requests();
    let (first, last) = (&requests[requests.len() - 2], &requests[requests.len() - 1]);
    assert!(!told(first).contains("previous summary was cut short"));
    assert!(told(last).contains("previous summary was cut short"));
    let (first, last) = (first.messages.messages(), last.messages.messages());
    assert_eq!(
        first.len(),
        last.len(),
        "the same conversation, asked again"
    );
    for at in 0..first.len() - 1 {
        assert_eq!(first[at].content_json(), last[at].content_json());
    }
    assert_eq!(compaction_edits(&journal), 1);
}

#[tokio::test]
async fn a_summary_that_was_cut_short_is_refused_and_the_conversation_stays_as_it_was() {
    let provider = Simulated::new(200_000);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    session.turn("prompt 1").await;
    session.turn("prompt 2").await;

    provider.summaries(Summaries::CutShort);
    let Event::Error { message, .. } = session.compact(None).await else {
        panic!("a summary cut at max_tokens was accepted");
    };
    assert!(message.contains("cut short"), "{message}");
    assert!(journal.edits().is_empty(), "nothing was journaled");

    session.turn("prompt 3").await;
    let told = told(&provider.requests().pop().unwrap());
    assert!(
        told.contains("prompt 1") && told.contains("prompt 2") && told.contains("prompt 3"),
        "{told}"
    );
    assert!(!told.contains("continued from a previous conversation"));
    assert!(!told.contains("Primary Request and"));
}

#[tokio::test]
async fn an_interrupt_during_the_summary_of_a_manual_compaction_changes_nothing() {
    let provider = Simulated::new(200_000);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    session.turn("prompt 1").await;
    session.turn("prompt 2").await;
    let rows = journal.rows().len();

    provider.summaries(Summaries::Hang);
    session.send(Command::Compact { instructions: None }).await;
    while provider.summary_requests() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    session.send(Command::Interrupt).await;
    assert!(matches!(session.next().await, Event::Interrupted { .. }));
    assert!(journal.edits().is_empty());
    assert_eq!(journal.rows().len(), rows);

    provider.summaries(Summaries::Written);
    session.turn("prompt 3").await;
    let told = told(&provider.requests().pop().unwrap());
    assert!(
        told.contains("prompt 1") && told.contains("prompt 2"),
        "{told}"
    );
    assert!(!told.contains("continued from a previous conversation"));
}

#[tokio::test]
async fn an_interrupt_during_the_summary_of_the_threshold_leaves_the_turn_to_be_asked_again() {
    let provider = Simulated::new(WINDOW);
    provider.summaries(Summaries::Hang);
    let journal = Arc::new(RecordingJournal::default());
    // A model that is not masked: only the compaction frees tokens.
    let mut session = Harness::open(
        &core_on("claude-sonnet-5-5", provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    let mut turns = 0;
    loop {
        turns += 1;
        assert!(turns < 200, "the threshold was never reached");
        if session
            .turn_until_summary(&provider, &format!("prompt {turns}"))
            .await
            .is_none()
        {
            break;
        }
    }
    let rows = journal.rows().len();
    session.send(Command::Interrupt).await;
    loop {
        if matches!(session.next().await, Event::Interrupted { .. }) {
            break;
        }
    }
    assert_eq!(compaction_edits(&journal), 0);
    assert_eq!(
        journal.rows().len(),
        rows,
        "the messages are in the journal as they were"
    );

    provider.summaries(Summaries::Written);
    let events = session.turn("again").await;
    assert_eq!(
        compactions(&events),
        1,
        "the conversation is compacted by the next turn"
    );
    assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));
}

#[tokio::test]
async fn a_provider_that_reports_no_usage_is_estimated_from_the_bytes() {
    let provider = Simulated::new(WINDOW);
    provider.reports_usage.store(false, Ordering::Relaxed);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    let mut compacted = 0;
    for turn in 1..=80 {
        let events = session.turn(&format!("prompt {turn}")).await;
        assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));
        compacted += compactions(&events);
    }
    assert!(
        compacted >= 1,
        "an estimate anchored on zero never reaches the threshold"
    );
}

/// The models whose reasoning the API keeps from turn to turn, and OpenAI's (ADR 0018).
const NOT_REWRITTEN: [&str; 6] = [
    "claude-fable-5-1",
    "claude-mythos-5-2",
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "gpt-5.6",
];

fn masks(journal: &RecordingJournal) -> usize {
    journal
        .parsed_edits()
        .iter()
        .filter(|edit| matches!(edit, ContextEdit::Mask { .. }))
        .count()
}

#[tokio::test]
async fn the_simulated_api_refuses_a_conversation_masked_after_signed_reasoning() {
    let provider = Simulated::reasoning(WINDOW);
    let journal = Arc::new(RecordingJournal::default());
    // A summary that costs a lot to write: only the masking pays.
    let core = core_with(
        "test-model",
        ContextPolicy {
            prices: PriceOverride {
                read: Some(1.0),
                write: Some(1.0),
                output: Some(1_000.0),
                ttl: None,
            },
            ..ContextPolicy::default()
        },
        provider.clone(),
        journal.clone(),
    );
    let mut session = Harness::open(&core, ResumedHistory::default());
    let mut refused = None;
    for turn in 1..=40 {
        let events = session.turn(&format!("prompt {turn}")).await;
        if let Some(Event::Error { kind, .. }) = events.last() {
            refused = Some(*kind);
            break;
        }
    }
    assert_eq!(refused, Some(ErrorKind::InvalidRequest));
    assert!(masks(&journal) > 0, "the refusal follows a masking");
}

#[tokio::test]
async fn a_model_that_keeps_its_reasoning_is_never_masked_nor_compacted_with_a_kept_turn() {
    for model in NOT_REWRITTEN {
        let provider = Simulated::reasoning(WINDOW);
        let journal = Arc::new(RecordingJournal::default());
        let core = core_on(model, provider.clone(), journal.clone());
        let mut live = Harness::open(&core, ResumedHistory::default());

        let mut compacted = 0;
        for turn in 1..=60 {
            let events = live.turn(&format!("prompt {turn}")).await;
            assert!(
                matches!(events.last(), Some(Event::TurnEnd { .. })),
                "{model}, turn {turn}: {:?}",
                events.last()
            );
            compacted += compactions(&events);
        }
        assert!(compacted >= 3, "{model}: {compacted} compactions");

        // On demand too: the recent turns stay out of it, and the next turn is accepted.
        let event = live.compact(None).await;
        assert!(
            matches!(event, Event::Compacted { .. }),
            "{model}: {event:?}"
        );
        let events = live.turn("after the manual compaction").await;
        assert!(
            matches!(events.last(), Some(Event::TurnEnd { .. })),
            "{model}: {:?}",
            events.last()
        );

        assert_eq!(masks(&journal), 0, "{model}");
        let edits = journal.parsed_edits();
        assert!(edits.iter().any(|edit| matches!(
            edit,
            ContextEdit::Compact {
                trigger: CompactTrigger::Manual,
                ..
            }
        )));
        for edit in &edits {
            if let ContextEdit::Compact { kept, .. } = edit {
                assert_eq!(*kept, 0, "{model}: a compaction kept {kept} messages");
            }
        }
        assert!(
            provider
                .requests()
                .iter()
                .all(|request| !told(request).contains("masked to save context")),
            "{model}: the model was shown a stub"
        );
    }
}

#[tokio::test]
async fn a_masking_already_in_the_journal_is_replayed_as_it_was_on_a_model_that_is_not_rewritten() {
    let provider = Simulated::new(WINDOW);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    let mut turns = 0;
    while masks(&journal) == 0 {
        turns += 1;
        assert!(turns < 40, "no masking after {turns} turns");
        session.turn(&format!("prompt {turn}", turn = turns)).await;
    }

    for model in NOT_REWRITTEN {
        let resumed = Simulated::reasoning(WINDOW);
        let after = Arc::new(RecordingJournal::default());
        let history = ResumedHistory::replay(&sid(), journal.rows(), journal.edits()).unwrap();
        let mut session = Harness::open(&core_on(model, resumed.clone(), after.clone()), history);
        let events = session.turn("after the resume").await;
        assert!(
            matches!(events.last(), Some(Event::TurnEnd { .. })),
            "{model}: {:?}",
            events.last()
        );
        assert!(
            told(&resumed.requests()[0]).contains("masked to save context"),
            "{model}: the stub of the journal is replayed"
        );
        assert_eq!(masks(&after), 0, "{model}");
    }
}

const GPT: &str = "gpt-5.6";

fn opaque_edits(journal: &RecordingJournal) -> Vec<ContextEdit> {
    journal
        .parsed_edits()
        .into_iter()
        .filter(|edit| matches!(edit, ContextEdit::Opaque { .. }))
        .collect()
}

/// Whether `after` is the conversation of `before` with something added at the end.
fn extends(before: &Request, after: &Request) -> bool {
    let (before, after) = (before.messages.messages(), after.messages.messages());
    before.len() <= after.len()
        && before
            .iter()
            .zip(&after)
            .all(|(a, b)| a.role() == b.role() && a.content_json() == b.content_json())
}

/// Whether the message after the items of a request starts with the reasoning written by the call
/// that compacted.
fn reasoning_follows_the_items(request: &Request) -> bool {
    let sent = request.messages.messages();
    let Some(at) = sent.iter().position(|message| {
        message
            .message()
            .content
            .iter()
            .any(ContentBlock::is_compaction)
    }) else {
        return false;
    };
    let ContentBlock::Thinking { signature, .. } = &sent[at].message().content[0] else {
        return false;
    };
    let n = signature.trim_start_matches("openai-compaction:");
    sent.get(at + 1).is_some_and(|next| {
        next.message().content.first() == Some(&reasoning_of(n.parse().unwrap()))
    })
}

#[tokio::test]
async fn an_openai_session_is_compacted_by_the_provider_with_no_drift_and_resumes_the_same() {
    let provider = Simulated::openai(WINDOW, Server::Compacts);
    let journal = Arc::new(RecordingJournal::default());
    // The cost model would compact before the provider does: only the ceiling is left to it.
    let policy = ContextPolicy {
        autocompact: Autocompact::Off,
        ..ContextPolicy::default()
    };
    let mut live = Harness::open(
        &core_with(GPT, policy.clone(), provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    let mut compacted = 0;
    for turn in 1..=60 {
        let events = live.turn(&format!("prompt {turn}")).await;
        assert!(
            matches!(events.last(), Some(Event::TurnEnd { .. })),
            "turn {turn}: {:?}",
            events.last()
        );
        compacted += compactions(&events);
    }
    assert!(compacted >= 3, "{compacted} compactions");

    // The provider did it at the threshold: no summary, no order, no masking.
    let requests = provider.requests();
    assert_eq!(provider.summary_requests(), 0);
    assert!(
        requests
            .iter()
            .all(|request| matches!(request.compaction, Compaction::Threshold(_)))
    );
    assert_eq!(masks(&journal), 0);
    assert_eq!(opaque_edits(&journal).len(), compacted);
    assert_eq!(journal.parsed_edits().len(), compacted);
    assert!(
        provider.tokens().iter().all(|tokens| *tokens < WINDOW),
        "the largest request is {} tokens",
        provider.tokens().iter().max().unwrap()
    );

    // The client rewrites nothing of its own: a request is the one before it and what came after,
    // except at the compactions, where the items stand for everything before.
    let breaks: Vec<_> = requests
        .windows(2)
        .filter(|pair| !extends(&pair[0], &pair[1]))
        .collect();
    assert_eq!(breaks.len(), compacted, "drift outside of the compactions");
    // The reasoning of the call that compacted goes on after its items.
    for pair in &breaks {
        assert!(reasoning_follows_the_items(&pair[1]));
    }

    // A resume from the journal sends what the live session sends next.
    let resumed_provider = Simulated::openai(WINDOW, Server::Compacts);
    let history = ResumedHistory::replay(&sid(), journal.rows(), journal.edits()).unwrap();
    let mut resumed = Harness::open(
        &core_with(
            GPT,
            policy,
            resumed_provider.clone(),
            Arc::new(RecordingJournal::default()),
        ),
        history,
    );
    live.turn("after").await;
    resumed.turn("after").await;
    assert_eq!(
        resumed_provider.requests()[0].messages,
        provider.requests()[requests.len()].messages,
        "the first request after the resume"
    );
}

/// A model with a cache that lives five minutes and may be masked, at the prices of its family.
const CACHED: &str = "claude-sonnet-4-5";

#[tokio::test]
async fn a_session_resumed_after_its_cache_expired_is_cleaned_before_its_first_send() {
    let provider = Simulated::new(WINDOW);
    let journal = Arc::new(RecordingJournal::default());
    let live = core_with(
        CACHED,
        ContextPolicy::default(),
        provider.clone(),
        journal.clone(),
    );
    let mut session = Harness::open(&live, ResumedHistory::default());
    for turn in 1..=5 {
        session.turn(&format!("prompt {turn}")).await;
    }
    assert_eq!(
        masks(&journal),
        0,
        "a warm cache is not broken for so little"
    );
    assert!(
        journal
            .decisions()
            .iter()
            .all(|decision| decision.action == Action::Continue)
    );

    // The next run finds the same conversation with a cache that is gone.
    let resumed = Simulated::new(WINDOW);
    let after = Arc::new(RecordingJournal::default());
    let history = ResumedHistory::replay(&sid(), journal.rows(), journal.edits()).unwrap();
    let core = core_with(
        CACHED,
        ContextPolicy::default(),
        resumed.clone(),
        after.clone(),
    );
    let mut session = Harness::open(&core, history);
    let events = session.turn("after the pause").await;
    assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));

    let first = resumed.requests().remove(0);
    assert!(
        told(&first).contains("masked to save context"),
        "the first send is already cleaned"
    );
    assert_eq!(masks(&after), 1);
    let decisions = after.decisions();
    let decision = &decisions[0];
    assert_eq!(
        (decision.action, decision.reason),
        (Action::Mask, Reason::Cost)
    );
    assert!(decision.inputs.cold);
    assert_eq!(
        after.cache_turns()[0].miss,
        Some(MissCause::OwnEdit(Some(1))),
        "the miss of the first call names the decision"
    );
}

#[tokio::test]
async fn the_order_to_compact_replaces_the_summary_when_the_provider_does_not_serve_the_threshold()
{
    let provider = Simulated::openai(WINDOW, Server::OnOrder);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core_on(GPT, provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    let mut compacted = 0;
    for turn in 1..=60 {
        let events = session.turn(&format!("prompt {turn}")).await;
        assert!(
            matches!(events.last(), Some(Event::TurnEnd { .. })),
            "turn {turn}: {:?}",
            events.last()
        );
        compacted += compactions(&events);
    }
    assert!(compacted >= 3, "{compacted} compactions");
    let orders = provider
        .requests()
        .iter()
        .filter(|request| request.compaction == Compaction::Trigger)
        .count();
    assert_eq!(orders, compacted, "one order per compaction");
    assert_eq!(provider.summary_requests(), 0);
    assert_eq!(opaque_edits(&journal).len(), compacted);
    assert_eq!(masks(&journal), 0);
    assert!(provider.tokens().iter().all(|tokens| *tokens < WINDOW));
}

#[tokio::test]
async fn a_manual_compaction_on_openai_goes_through_the_endpoint_and_keeps_nothing_but_the_items() {
    let provider = Simulated::openai(200_000, Server::Compacts);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core_on(GPT, provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    for turn in 1..=3 {
        session.turn(&format!("prompt {turn}")).await;
    }
    let Event::Compacted {
        trigger,
        tokens_before,
        tokens_after,
        usage,
        ..
    } = session.compact(None).await
    else {
        panic!("a compaction was expected");
    };
    assert_eq!(trigger, CompactTrigger::Manual);
    assert!(tokens_after < tokens_before);
    assert_eq!(usage.input_tokens, 100, "what the endpoint consumed");
    assert_eq!(provider.summary_requests(), 0);
    assert!(matches!(
        opaque_edits(&journal).as_slice(),
        [ContextEdit::Opaque {
            kept: 0,
            trigger: CompactTrigger::Manual,
            ..
        }]
    ));

    session.turn("next").await;
    let next = provider.requests().pop().unwrap();
    let sent = next.messages.messages();
    // The prompt joins the items, which are consecutive user blocks.
    assert_eq!(sent[0].message().content.first(), Some(&item(0)));
    assert!(told(&next).contains("next") && !told(&next).contains("prompt 3"));
}

#[tokio::test]
async fn instructions_for_the_summary_are_not_served_by_the_provider_compaction() {
    let provider = Simulated::openai(200_000, Server::Compacts);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core_on(GPT, provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    for turn in 1..=3 {
        session.turn(&format!("prompt {turn}")).await;
    }
    assert!(matches!(
        session.compact(Some("keep the file names")).await,
        Event::Compacted { .. }
    ));
    assert_eq!(provider.summary_requests(), 1);
    assert_eq!(compaction_edits(&journal), 1);
    assert!(opaque_edits(&journal).is_empty());
}

#[tokio::test]
async fn an_openai_model_that_refuses_its_compaction_is_summarized_by_the_session_and_not_asked_again()
 {
    let provider = Simulated::openai(WINDOW, Server::Declines);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core_on(GPT, provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    let mut compacted = 0;
    for turn in 1..=60 {
        let events = session.turn(&format!("prompt {turn}")).await;
        assert!(
            matches!(events.last(), Some(Event::TurnEnd { .. })),
            "turn {turn}: {:?}",
            events.last()
        );
        compacted += compactions(&events);
    }
    assert!(compacted >= 3, "{compacted} compactions");
    let requests = provider.requests();
    let orders = requests
        .iter()
        .filter(|request| request.compaction == Compaction::Trigger)
        .count();
    assert_eq!(
        orders, 1,
        "refused once, then the session goes on by itself"
    );
    assert_eq!(provider.summary_requests(), compacted);
    assert_eq!(compaction_edits(&journal), compacted);
    assert!(opaque_edits(&journal).is_empty());
    assert_eq!(requests.last().unwrap().compaction, Compaction::Off);
}

#[tokio::test]
async fn a_provider_without_compaction_is_never_asked_for_one() {
    let provider = Simulated::new(WINDOW);
    let mut session = Harness::open(
        &core(provider.clone(), Arc::new(RecordingJournal::default())),
        ResumedHistory::default(),
    );
    for turn in 1..=20 {
        session.turn(&format!("prompt {turn}")).await;
    }
    assert!(
        provider
            .requests()
            .iter()
            .all(|request| request.compaction == Compaction::Off)
    );
}

#[tokio::test]
async fn a_pinned_fact_survives_a_compaction_and_is_replayed_on_resume() {
    const FACT: &str = "the database is postgres 16";
    let provider = Simulated::new(200_000);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    session.turn("prompt 1").await;
    session.send(Command::Pin { text: FACT.into() }).await;
    let Event::ContextChanged { change, .. } = session.next().await else {
        panic!("a pin is answered with the change");
    };
    assert_eq!(change, ContextChange::Pinned { text: FACT.into() });
    session.turn("prompt 2").await;
    assert!(matches!(
        session.compact(None).await,
        Event::Compacted { .. }
    ));
    session.turn("prompt 3").await;
    assert!(
        told(&provider.requests().pop().unwrap()).contains(FACT),
        "the fact is in what the model reads after the summary"
    );

    let resumed = Simulated::new(200_000);
    let history = ResumedHistory::replay(&sid(), journal.rows(), journal.edits()).unwrap();
    let mut session = Harness::open(
        &core(resumed.clone(), Arc::new(RecordingJournal::default())),
        history,
    );
    session.turn("after").await;
    let told = told(&resumed.requests()[0]);
    assert!(told.contains(FACT) && told.contains("continued from a previous conversation"));
}

#[tokio::test]
async fn autocompact_off_leaves_the_masking_alone_and_only_the_ceiling_compacts() {
    let provider = Simulated::new(WINDOW);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()),
        ResumedHistory::default(),
    );
    session
        .send(Command::Autocompact {
            setting: Autocompact::Off,
        })
        .await;
    let Event::ContextChanged { change, .. } = session.next().await else {
        panic!("the setting is answered with the change");
    };
    assert!(matches!(
        change,
        ContextChange::Autocompact {
            setting: Autocompact::Off,
            ..
        }
    ));

    let mut compacted = 0;
    for turn in 1..=40 {
        let events = session.turn(&format!("prompt {turn}")).await;
        assert!(matches!(events.last(), Some(Event::TurnEnd { .. })));
        compacted += compactions(&events);
    }
    assert!(compacted >= 1, "the ceiling still forces a compaction");
    assert_eq!(masks(&journal), 0, "nothing else rewrites");
    assert!(
        journal
            .decisions()
            .iter()
            .all(|decision| decision.reason == Reason::Ceiling)
    );
    assert!(provider.tokens().iter().all(|tokens| *tokens < WINDOW));
}

/// [`core_on`] for a session that expects to end at the next turn: a summary costs more than it
/// saves, and clearing the old outputs is what pays.
fn core_ending(model: &str, provider: Arc<Simulated>, journal: Arc<RecordingJournal>) -> Core {
    core_with(
        model,
        ContextPolicy {
            prices: PriceOverride {
                read: Some(1.0),
                write: Some(1.0),
                output: Some(4.0),
                ttl: None,
            },
            horizon_turns: Some(1),
            ..ContextPolicy::default()
        },
        provider,
        journal,
    )
}

/// The requests of a conversation, the ones that ask for a summary left out.
fn calls_of(provider: &Simulated) -> Vec<Request> {
    provider
        .requests()
        .into_iter()
        .filter(|request| !asks_for_a_summary(request))
        .collect()
}

#[tokio::test]
async fn the_old_results_of_a_model_that_keeps_its_reasoning_are_cleared_by_the_api_as_decided() {
    let provider = Simulated::managed(WINDOW, Anthropic::Accepts);
    let journal = Arc::new(RecordingJournal::default());
    let core = core_ending("claude-opus-5-5", provider.clone(), journal.clone());
    let mut live = Harness::open(&core, ResumedHistory::default());

    for turn in 1..=40 {
        let events = live.turn(&format!("prompt {turn}")).await;
        assert!(
            matches!(events.last(), Some(Event::TurnEnd { .. })),
            "turn {turn}: {:?}",
            events.last()
        );
    }

    let calls = calls_of(&provider);
    let armed = calls
        .iter()
        .position(|request| !request.clearing.is_empty())
        .unwrap_or_else(|| {
            panic!(
                "the cost model decided on a clearing: {:#?}",
                journal
                    .decisions()
                    .iter()
                    .map(|decision| (decision.action, decision.reason, decision.inputs))
                    .collect::<Vec<_>>()
            )
        });
    assert!(armed > 0, "nothing is asked before the cost model decides");
    // From then on the same value at each request: the API clears the same results each time.
    let asked = calls[armed].clearing.clone();
    assert!(
        calls[armed..]
            .iter()
            .all(|request| request.clearing == asked)
    );
    let tool_uses = asked.tool_uses.expect("tool results are cleared");
    assert_eq!(tool_uses.keep, 3);
    assert!(
        tool_uses
            .exclude_tools
            .iter()
            .any(|tool| tool == "TodoWrite")
    );
    assert!(tool_uses.trigger_tokens > 0);
    assert_eq!(
        tool_uses.clear_at_least, 0,
        "a cache that costs nothing to break asks for no least"
    );
    assert_eq!(asked.thinking, Some(tmrw_provider::ThinkingKeep::All));
    // The decision is the journal's, the history is not touched, and the ceiling is the API's.
    assert!(
        journal
            .decisions()
            .iter()
            .any(|decision| decision.action == Action::Mask)
    );
    assert_eq!(masks(&journal), 0);
    assert!(
        calls
            .iter()
            .all(|request| matches!(request.compaction, Compaction::Threshold(_)))
    );
    assert!(
        calls
            .iter()
            .all(|request| !told(request).contains("masked to save context"))
    );
}

#[tokio::test]
async fn a_provider_that_declines_the_clearing_and_the_compaction_is_not_asked_again() {
    let provider = Simulated::managed(WINDOW, Anthropic::Declines);
    let journal = Arc::new(RecordingJournal::default());
    let core = core_ending("claude-opus-5-5", provider.clone(), journal.clone());
    let mut live = Harness::open(&core, ResumedHistory::default());

    for turn in 1..=40 {
        let events = live.turn(&format!("prompt {turn}")).await;
        assert!(
            matches!(events.last(), Some(Event::TurnEnd { .. })),
            "turn {turn}: {:?}",
            events.last()
        );
    }

    let calls = calls_of(&provider);
    assert!(matches!(calls[0].compaction, Compaction::Threshold(_)));
    assert!(
        calls[1..]
            .iter()
            .all(|request| request.compaction == Compaction::Off),
        "the compaction is declined once"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|request| !request.clearing.is_empty())
            .count(),
        1,
        "the clearing is asked once, then declined"
    );
    assert_eq!(masks(&journal), 0);
}

#[tokio::test]
async fn an_interactive_session_keeps_its_end_for_the_hour_that_the_waits_to_come_pay_for() {
    let provider = Simulated::reasoning(WINDOW * 10);
    let journal = Arc::new(RecordingJournal::default());
    let core = opened_with(
        "claude-opus-5-5",
        ContextPolicy::default(),
        provider.clone(),
        journal.clone(),
        Some("the project context ".repeat(2_000)),
    );
    let mut live = Harness::open(&core, ResumedHistory::default());

    for turn in 1..=12 {
        live.turn(&format!("prompt {turn}")).await;
    }

    // Eight turns to come, each with odds of 0,3 that the person comes back after the short
    // lifetime: what follows the frozen context is kept for the hour from the first call on,
    // and never written again for a switch back.
    assert!(calls_of(&provider).iter().all(|request| request.long_turn));
}

#[tokio::test]
async fn a_session_with_one_wait_to_come_writes_the_first_end_short_and_stays_so() {
    let provider = Simulated::reasoning(WINDOW * 10);
    let journal = Arc::new(RecordingJournal::default());
    let core = core_with(
        "claude-opus-5-5",
        ContextPolicy {
            horizon_turns: Some(1),
            ..ContextPolicy::default()
        },
        provider.clone(),
        journal.clone(),
    );
    let mut live = Harness::open(&core, ResumedHistory::default());

    for turn in 1..=12 {
        live.turn(&format!("prompt {turn}")).await;
    }

    // One wait at 0,3 does not pay the first end at the long price, and going long later would
    // write every short entry again: the calls follow each other within the short lifetime.
    assert!(calls_of(&provider).iter().all(|request| !request.long_turn));
}

#[tokio::test]
async fn a_run_nobody_waits_on_never_writes_its_end_for_the_hour() {
    let provider = Simulated::reasoning(WINDOW * 10);
    let journal = Arc::new(RecordingJournal::default());
    let core = opened_with(
        "claude-opus-5-5",
        ContextPolicy {
            interactive: false,
            ..ContextPolicy::default()
        },
        provider.clone(),
        journal.clone(),
        Some("the project context ".repeat(2_000)),
    );
    let mut live = Harness::open(&core, ResumedHistory::default());

    for turn in 1..=12 {
        live.turn(&format!("prompt {turn}")).await;
    }

    assert!(calls_of(&provider).iter().all(|request| !request.long_turn));
}

#[tokio::test]
async fn a_cache_with_one_lifetime_never_asks_for_the_long_one() {
    let provider = Simulated::new(WINDOW * 10);
    let journal = Arc::new(RecordingJournal::default());
    let core = core_with(
        "gpt-6.1",
        ContextPolicy::default(),
        provider.clone(),
        journal.clone(),
    );
    let mut live = Harness::open(&core, ResumedHistory::default());

    for turn in 1..=12 {
        live.turn(&format!("prompt {turn}")).await;
    }

    assert!(provider.requests().iter().all(|request| !request.long_turn));
}

/// Hooks of `settings`, run in `dir`.
fn hooks_of(dir: &std::path::Path, settings: serde_json::Value) -> tmrw_hooks::Hooks {
    let mut set = tmrw_hooks::HookSet::default();
    let warnings = set.add_settings(
        tmrw_hooks::Origin::Settings(tmrw_policy::Source::User),
        &settings,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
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
async fn pre_compact_hooks_instruct_the_summary_and_post_compact_hooks_read_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("post.json");
    let hooks = hooks_of(
        dir.path(),
        serde_json::json!({"hooks": {
            "PreCompact": [{"matcher": "manual", "hooks": [{"command": "echo 'Keep the API names.'"}]}],
            "PostCompact": [{"hooks": [{"command": format!("cat > {}", log.display())}]}],
        }}),
    );
    let provider = Simulated::new(200_000);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()).with_hooks(hooks),
        ResumedHistory::default(),
    );
    session.turn("prompt 1").await;
    session.turn("prompt 2").await;

    assert!(matches!(
        session.compact(None).await,
        Event::Compacted { .. }
    ));

    let asked = provider
        .requests()
        .into_iter()
        .find(asks_for_a_summary)
        .unwrap();
    assert!(
        told(&asked).contains("Keep the API names."),
        "{}",
        told(&asked)
    );
    let post: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&log).unwrap()).unwrap();
    assert_eq!(post["hook_event_name"], "PostCompact");
    assert_eq!(post["trigger"], "manual");
    assert!(
        post["compact_summary"]
            .as_str()
            .is_some_and(|summary| !summary.is_empty())
    );
}

#[tokio::test]
async fn a_pre_compact_hook_that_exits_2_blocks_the_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = hooks_of(
        dir.path(),
        serde_json::json!({"hooks": {"PreCompact": [{"hooks": [{"command": "echo 'not now' >&2; exit 2"}]}]}}),
    );
    let provider = Simulated::new(200_000);
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone()).with_hooks(hooks),
        ResumedHistory::default(),
    );
    session.turn("prompt 1").await;
    session.turn("prompt 2").await;

    let Event::Error { message, .. } = session.compact(None).await else {
        panic!("the hook blocks");
    };
    assert!(
        message.starts_with("PreCompact hook blocked the compaction: "),
        "{message}"
    );
    assert!(message.contains("not now"), "{message}");
    assert_eq!(provider.summary_requests(), 0);
    assert!(journal.edits().is_empty());
}
