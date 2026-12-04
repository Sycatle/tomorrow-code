//! The relay of ADR 0018: while its person is away, a session prepares the summary of its
//! conversation on the warm prefix; the person who comes back after the cache expired goes on
//! from the summary, in a new chapter, and `/full` goes back to the whole history. A person who
//! comes back before the expiry throws the summary away, and the session counts the loss.
//!
//! The time is virtual: a test sleeps through the absence and the session does what it does.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use tmrw_core::{
    Action, AgentConfig, Command, ContextEdit, ContextPolicy, Core, Decision, Event, Journal,
    JournaledEdit, JournaledMessage, RelayPolicy, ResumedHistory, SessionId,
};
use tmrw_provider::{
    AccountSwitch, CacheMode, CacheTurn, Capabilities, ContentBlock, ErrorKind, Message, Provider,
    ProviderError, Request, Role, SharedMessage, StopReason, StreamEvent, Usage,
};
use tmrw_tools::ToolRegistry;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// A model of the Claude family that keeps a conversation cached for five minutes.
const MODEL: &str = "claude-sonnet-5-5";
/// What the entry of the cache lives after a call.
const TTL: Duration = Duration::from_secs(300);
/// An absence that outlasts the entry, refreshed by the read of a summary written during it.
const AWAY: Duration = Duration::from_secs(700);
/// The bytes of a prompt that weighs about 150 000 tokens.
const BIG: usize = 600_000;

/// What a request cost, in units of the price of an input token, at the prices of the model:
/// a read at 0,05, a write at 1,25 and an output token at 5.
fn bill(usage: &Usage) -> f64 {
    usage.input_tokens as f64
        + 0.05 * usage.cache_read_input_tokens as f64
        + 1.25 * usage.cache_creation_input_tokens as f64
        + 5.0 * usage.output_tokens as f64
}

/// What the provider saw of a call.
#[derive(Clone)]
struct Call {
    request: Request,
    usage: Usage,
    summary: bool,
}

/// The last request that left an entry in the cache.
struct Entry {
    at: Instant,
    messages: Vec<String>,
}

/// A model with a prompt cache that behaves as Anthropic's: what a request shares with the
/// last one is read while the entry lives, five minutes after the last call, and written
/// otherwise. It answers a request for a summary with one.
struct Cached {
    entry: Mutex<Option<Entry>>,
    calls: Mutex<Vec<Call>>,
    /// The next summary never comes.
    hangs: AtomicBool,
    /// The summaries take a minute to come.
    slow: AtomicBool,
}

impl Cached {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entry: Mutex::default(),
            calls: Mutex::default(),
            hangs: AtomicBool::new(false),
            slow: AtomicBool::new(false),
        })
    }

    fn slow_summaries(&self) {
        self.slow.store(true, Ordering::Relaxed);
    }

    fn hang_on_the_next_summary(&self) {
        self.hangs.store(true, Ordering::Relaxed);
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn summaries(&self) -> usize {
        self.calls().iter().filter(|call| call.summary).count()
    }

    /// What the call of the entry reads of `request`, in tokens, and what it holds in all.
    fn cached(&self, request: &Request) -> (u64, u64) {
        let sent = messages_of(request);
        let system = request.system.len() as u64 / 4;
        let total = system + sent.iter().map(|m| m.len() as u64 / 4).sum::<u64>();
        let mut entry = self.entry.lock().unwrap();
        let read = match entry.as_ref() {
            Some(entry) if entry.at.elapsed() < TTL => {
                let shared = entry
                    .messages
                    .iter()
                    .zip(&sent)
                    .take_while(|(a, b)| a == b)
                    .map(|(_, b)| b.len() as u64 / 4)
                    .sum::<u64>();
                system + shared
            }
            _ => 0,
        };
        *entry = Some(Entry {
            at: Instant::now(),
            messages: sent,
        });
        (read, total)
    }
}

fn messages_of(request: &Request) -> Vec<String> {
    request
        .messages
        .messages()
        .iter()
        .map(|message| format!("{:?}:{}", message.role(), message.content_json()))
        .collect()
}

fn asks_for_a_summary(request: &Request) -> bool {
    request
        .messages
        .last()
        .is_some_and(|last| last.content_json().contains("Primary Request and Intent"))
}

impl Provider for Cached {
    fn stream(&self, request: Request) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        let summary = asks_for_a_summary(&request);
        if summary && self.hangs.swap(false, Ordering::Relaxed) {
            return futures::stream::pending().boxed();
        }
        let (read, total) = self.cached(&request);
        let usage = Usage {
            input_tokens: 0,
            output_tokens: 10,
            cache_read_input_tokens: read,
            cache_creation_input_tokens: total - read,
            ..Usage::default()
        };
        let n = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(Call {
                request,
                usage,
                summary,
            });
            calls.len()
        };
        let text = match summary {
            true => format!("<analysis>thinking</analysis><summary>summary {n}</summary>"),
            false => format!("answer {n}"),
        };
        let done = futures::stream::iter([Ok(StreamEvent::MessageDone {
            message: Message {
                role: Role::Assistant,
                content: vec![ContentBlock::text(text)],
            },
            usage,
            stop_reason: StopReason::EndTurn,
        })]);
        match summary && self.slow.load(Ordering::Relaxed) {
            true => futures::stream::once(tokio::time::sleep(Duration::from_secs(60)))
                .filter_map(|()| async { None })
                .chain(done)
                .boxed(),
            false => done.boxed(),
        }
    }

    fn capabilities(&self, _model: &str) -> Capabilities {
        Capabilities {
            max_context: 1_000_000,
            cache: CacheMode::Breakpoints,
            min_output_tokens: 16,
            ..Capabilities::default()
        }
    }
}

/// The messages and the edits the core wrote, in order, as a journal holds them.
#[derive(Default)]
struct RecordingJournal {
    messages: Mutex<Vec<SharedMessage>>,
    edits: Mutex<Vec<JournaledEdit>>,
    decisions: Mutex<Vec<Decision>>,
    cache_turns: Mutex<usize>,
}

impl RecordingJournal {
    fn decisions(&self) -> Vec<Decision> {
        self.decisions.lock().unwrap().clone()
    }

    fn actions(&self, action: Action) -> usize {
        self.decisions()
            .iter()
            .filter(|decision| decision.action == action)
            .count()
    }

    fn cache_turns(&self) -> usize {
        *self.cache_turns.lock().unwrap()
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

    fn chapters(&self) -> usize {
        self.parsed_edits()
            .iter()
            .filter(|edit| matches!(edit, ContextEdit::Chapter { .. }))
            .count()
    }

    fn abandons(&self) -> usize {
        self.parsed_edits()
            .iter()
            .filter(|edit| matches!(edit, ContextEdit::ChapterAbandon { .. }))
            .count()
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

    fn cache_turn(&self, _: &SessionId, _: &CacheTurn) -> BoxFuture<'static, ()> {
        *self.cache_turns.lock().unwrap() += 1;
        Box::pin(async {})
    }
}

fn sid() -> SessionId {
    SessionId("relay".into())
}

fn core(provider: Arc<Cached>, journal: Arc<RecordingJournal>, relay: RelayPolicy) -> Core {
    Core::new(AgentConfig {
        provider,
        tools: Arc::new(ToolRegistry::new),
        model: MODEL.into(),
        system: "test system".into(),
        context: None,
        allowed_tools: None,
        effort: None,
        journal: Some(journal),
        max_turns: None,
    })
    .with_context(ContextPolicy {
        relay,
        ..ContextPolicy::default()
    })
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

    /// The events up to the one that closes the turn, or the error that stops it.
    async fn until_the_end(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), self.events.recv())
                .await
                .expect("no event within 10 s")
                .expect("event channel closed");
            let closes = matches!(event, Event::TurnEnd { .. } | Event::Error { .. });
            events.push(event);
            if closes {
                return events;
            }
        }
    }

    async fn turn(&mut self, prompt: &str) -> Vec<Event> {
        self.send(Command::Prompt {
            text: prompt.into(),
            images: Vec::new(),
        })
        .await;
        self.until_the_end().await
    }

    /// The person leaves for `away`, and the session does what it does with the time.
    async fn away(&self, away: Duration) {
        tokio::time::sleep(away).await;
    }
}

fn big() -> String {
    format!("the whole code base {}", "word ".repeat(BIG / 5))
}

fn ends_well(events: &[Event]) -> bool {
    matches!(events.last(), Some(Event::TurnEnd { .. }))
}

fn chapters(events: &[Event]) -> Vec<(u32, u64, u64)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Chapter {
                chapter,
                tokens_before,
                tokens_after,
                ..
            } => Some((*chapter, *tokens_before, *tokens_after)),
            _ => None,
        })
        .collect()
}

fn told(request: &Request) -> String {
    request
        .messages
        .messages()
        .iter()
        .map(|message| message.content_json().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A person who is used to leaving for a long time, and a session of 150 000 tokens that is
/// about to be left: what the session knows of the gaps makes the summary worth preparing.
/// Returns the index of the first call of the session that is left.
async fn habitual_absentee(session: &mut Harness, provider: &Cached, big_session: bool) -> usize {
    session.turn("hello").await;
    for n in 1..=2 {
        session.away(AWAY).await;
        assert!(ends_well(&session.turn(&format!("back {n}")).await));
    }
    let from = provider.calls().len();
    if big_session {
        assert!(ends_well(&session.turn(&big()).await));
    } else {
        assert!(ends_well(&session.turn("one more thing").await));
    }
    from
}

fn cost_from(provider: &Cached, from: usize) -> f64 {
    provider
        .calls()
        .iter()
        .skip(from)
        .map(|call| bill(&call.usage))
        .sum()
}

#[tokio::test(start_paused = true)]
async fn a_session_that_waits_prepares_a_summary_and_the_late_return_opens_a_chapter() {
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone(), RelayPolicy::default()),
        ResumedHistory::default(),
    );
    habitual_absentee(&mut session, &provider, true).await;
    assert_eq!(
        (provider.summaries(), journal.chapters()),
        (0, 0),
        "a person who just spoke has no summary prepared"
    );

    // Warm, then ready: the summary is prepared a margin before the entry expires, on a read of
    // the warm prefix, and nothing is written to the conversation.
    session.away(Duration::from_secs(250)).await;
    assert_eq!(provider.summaries(), 1);
    let summary = provider
        .calls()
        .into_iter()
        .find(|call| call.summary)
        .unwrap();
    assert!(
        summary.usage.cache_read_input_tokens > 140_000,
        "{:?}",
        summary.usage
    );
    assert!(
        summary.usage.cache_creation_input_tokens < 2_000,
        "{:?}",
        summary.usage
    );
    assert_eq!(journal.actions(Action::Prepare), 1);
    assert_eq!(journal.chapters(), 0);

    // The entry the read renewed expires, and the person is still away.
    session.away(AWAY).await;
    assert_eq!(
        journal.chapters(),
        0,
        "nothing opens before the person is back"
    );
    assert_eq!(provider.summaries(), 1);

    let events = session.turn("and now the next step").await;
    assert!(ends_well(&events), "{:?}", events.last());
    let opened = chapters(&events);
    assert_eq!(opened.len(), 1, "{events:?}");
    let (chapter, before, after) = opened[0];
    assert_eq!(chapter, 2, "the conversation as it began is the first");
    assert!(
        before > 140_000 && after < 20_000,
        "{before} down to {after}"
    );
    assert_eq!((journal.chapters(), journal.abandons()), (1, 0));
    assert_eq!(journal.actions(Action::Relay), 1);
    let last = provider.calls().pop().unwrap().request;
    assert!(
        told(&last).contains("chapter:1"),
        "the chapter is readable from the note"
    );
    assert!(
        last.messages.messages().len() < 5,
        "the prompt goes on from the summary: {}",
        last.messages.messages().len()
    );
}

#[tokio::test(start_paused = true)]
async fn a_prompt_during_the_preparation_cuts_it_short_and_goes_on_as_it_is() {
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone(), RelayPolicy::default()),
        ResumedHistory::default(),
    );
    habitual_absentee(&mut session, &provider, true).await;
    provider.hang_on_the_next_summary();

    // The summary is being written, and does not come.
    session.away(Duration::from_secs(250)).await;
    assert_eq!(journal.actions(Action::Prepare), 1);
    assert_eq!(provider.summaries(), 0, "the request has not been answered");

    let events = session.turn("never mind, I am back").await;
    assert!(ends_well(&events), "{:?}", events.last());
    assert!(chapters(&events).is_empty());
    assert_eq!(journal.chapters(), 0);

    // The session is active again: the next wait is prepared like the first.
    session.away(AWAY).await;
    let events = session.turn("still here").await;
    assert!(ends_well(&events));
    assert!(
        chapters(&events).is_empty(),
        "the summary hung, there is none to go on from"
    );
}

#[tokio::test(start_paused = true)]
async fn a_return_before_the_expiry_throws_the_summary_away_and_counts_the_loss() {
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone(), RelayPolicy::default()),
        ResumedHistory::default(),
    );
    let from = habitual_absentee(&mut session, &provider, true).await;
    let held = cost_from(&provider, from);

    // The summary is ready at 210 s, the person is back at 400 s: the entry the read renewed
    // is warm.
    session.away(Duration::from_secs(400)).await;
    assert_eq!(provider.summaries(), 1);
    let events = session.turn("quick question").await;
    assert!(ends_well(&events));
    assert!(chapters(&events).is_empty());
    assert_eq!(journal.chapters(), 0);

    // The loss is a read of the prefix and the writing of the summary, and nothing else.
    let calls = provider.calls();
    let extra = cost_from(&provider, from) - held;
    let summary = calls.iter().find(|call| call.summary).unwrap();
    let answer = calls.last().unwrap();
    assert!(
        answer.usage.cache_read_input_tokens > 140_000,
        "the cache stayed warm"
    );
    let expected = bill(&summary.usage) + bill(&answer.usage);
    assert!((extra - expected).abs() < 1.0, "{extra} against {expected}");
    assert!(
        bill(&summary.usage) < 0.05 * 151_000.0 + 5.0 * 10.0 + 1.25 * 2_000.0,
        "r·P + o·S: {}",
        bill(&summary.usage)
    );

    session.send(Command::Context).await;
    let report = loop {
        match session.events.recv().await.unwrap() {
            Event::Context { report, .. } => break report,
            _ => continue,
        }
    };
    assert_eq!(report.cache.relays_lost.count, 1);
    assert!(report.cache.relays_lost.tokens > 140_000);
}

#[tokio::test(start_paused = true)]
async fn after_an_absence_a_big_session_costs_less_with_the_relay_than_with_the_cold_resume() {
    let relayed = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(relayed.clone(), journal.clone(), RelayPolicy::default()),
        ResumedHistory::default(),
    );
    habitual_absentee(&mut session, &relayed, true).await;
    let from = relayed.calls().len();
    session.away(AWAY).await;
    assert!(ends_well(&session.turn("next").await));
    assert!(ends_well(&session.turn("and one more").await));
    let with = cost_from(&relayed, from);

    let cold = Cached::new();
    let policy = RelayPolicy {
        enabled: false,
        ..RelayPolicy::default()
    };
    let cold_journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(cold.clone(), cold_journal.clone(), policy),
        ResumedHistory::default(),
    );
    habitual_absentee(&mut session, &cold, true).await;
    let from = cold.calls().len();
    session.away(AWAY).await;
    assert!(ends_well(&session.turn("next").await));
    assert!(ends_well(&session.turn("and one more").await));
    let without = cost_from(&cold, from);

    // Without a relay, the return pays the cold prefix, or compacts it then.
    assert_eq!(cold_journal.actions(Action::Prepare), 0);
    assert_eq!(cold_journal.chapters(), 0);
    assert!(
        with < 0.5 * without,
        "the relay costs {with}, the cold resume {without}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_small_session_has_no_relay_and_costs_what_it_costs_without_one() {
    let mut runs = Vec::new();
    for enabled in [true, false] {
        let provider = Cached::new();
        let journal = Arc::new(RecordingJournal::default());
        let policy = RelayPolicy {
            enabled,
            ..RelayPolicy::default()
        };
        let mut session = Harness::open(
            &core(provider.clone(), journal.clone(), policy),
            ResumedHistory::default(),
        );
        let from = habitual_absentee(&mut session, &provider, false).await;
        session.away(AWAY).await;
        assert!(ends_well(&session.turn("next").await));
        assert_eq!(provider.summaries(), 0);
        assert_eq!(journal.actions(Action::Prepare), 0);
        assert_eq!(journal.actions(Action::Relay), 0);
        assert_eq!(journal.chapters(), 0);
        runs.push((cost_from(&provider, from), provider.calls().len()));
    }
    assert_eq!(runs[0], runs[1], "the same calls, the same bill");
}

#[tokio::test(start_paused = true)]
async fn full_goes_back_to_the_whole_history_and_answers_the_prompt_that_opened_the_chapter() {
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone(), RelayPolicy::default()),
        ResumedHistory::default(),
    );
    habitual_absentee(&mut session, &provider, true).await;
    session.away(Duration::from_secs(250) + AWAY).await;
    let events = session.turn("the next step, please").await;
    assert_eq!(chapters(&events).len(), 1);
    let in_chapter = provider.calls().pop().unwrap().request;

    session.send(Command::Full).await;
    let events = session.until_the_end().await;
    assert!(ends_well(&events), "{events:?}");
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::ChapterAbandoned { chapter: 2, .. })),
        "{events:?}"
    );
    assert_eq!((journal.chapters(), journal.abandons()), (1, 1));
    let full = provider.calls().pop().unwrap().request;
    assert!(
        told(&full).contains("the whole code base"),
        "the history is back"
    );
    assert!(
        told(&full).contains("the next step, please"),
        "the prompt is answered again"
    );
    assert!(
        full.messages.messages().len() > in_chapter.messages.messages().len(),
        "the chapter's summary is no longer what the model reads"
    );

    // No chapter is left to go back from.
    session.send(Command::Full).await;
    let events = session.until_the_end().await;
    assert!(matches!(
        events.last(),
        Some(Event::Error {
            kind: ErrorKind::InvalidRequest,
            ..
        })
    ));
}

#[tokio::test(start_paused = true)]
async fn a_conversation_resumed_through_a_chapter_goes_on_from_the_summary() {
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone(), RelayPolicy::default()),
        ResumedHistory::default(),
    );
    habitual_absentee(&mut session, &provider, true).await;
    session.away(Duration::from_secs(250) + AWAY).await;
    let events = session.turn("the next step, please").await;
    assert_eq!(chapters(&events).len(), 1);
    session.turn("and the one after").await;
    let live = provider.calls().len();
    session.turn("a last one").await;
    let expected = provider.calls().pop().unwrap().request.messages;

    // The next run replays what the journal holds up to the last turn but one.
    let resumed = Cached::new();
    let rows = journal.rows();
    let edits = journal.edits();
    let history = ResumedHistory::replay(&sid(), rows[..rows.len() - 2].to_vec(), edits).unwrap();
    let mut again = Harness::open(
        &core(
            resumed.clone(),
            Arc::new(RecordingJournal::default()),
            RelayPolicy::default(),
        ),
        history,
    );
    assert!(live > 0);
    assert!(ends_well(&again.turn("a last one").await));
    assert_eq!(
        resumed.calls()[0].request.messages,
        expected,
        "the same request, from the summary"
    );
}

/// A person who is used to coming back a few minutes after the entry would have expired: the
/// session keeps it warm with a ping, a read of the prefix that writes nothing to the
/// conversation, and the return reads the prefix instead of writing it again.
#[tokio::test(start_paused = true)]
async fn a_person_back_just_after_the_expiry_finds_the_entry_kept_warm_by_a_ping() {
    const SOON: Duration = Duration::from_secs(400);
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone(), RelayPolicy::default()),
        ResumedHistory::default(),
    );
    session.turn("hello").await;
    for n in 1..=4 {
        session.away(SOON).await;
        assert!(ends_well(&session.turn(&format!("back {n}")).await));
    }
    assert!(ends_well(&session.turn(&big()).await));
    let pings = journal.actions(Action::Keep);
    let from = provider.calls().len();
    let turns = journal.cache_turns();

    session.away(SOON).await;
    assert_eq!(journal.actions(Action::Keep), pings + 1);
    assert_eq!(journal.actions(Action::Prepare), 0, "the ping costs less");
    assert_eq!(
        journal.cache_turns(),
        turns,
        "a ping is no turn: a resume would replay it as one"
    );
    let ping = provider.calls()[from].clone();
    assert_eq!(
        ping.request.max_tokens, 16,
        "the least the provider accepts"
    );
    assert!(ping.request.prewarm);
    assert!(
        ping.usage.cache_read_input_tokens > 140_000,
        "r·P: {:?}",
        ping.usage
    );

    let events = session.turn("next").await;
    assert!(ends_well(&events));
    let answer = provider.calls().pop().unwrap();
    assert!(
        answer.usage.cache_read_input_tokens > 140_000,
        "the entry was kept warm: {:?}",
        answer.usage
    );
    assert!(
        !told(&answer.request).contains("Keep-alive"),
        "the ping is not part of the conversation"
    );
    assert!(chapters(&events).is_empty());
}

/// With the pings off, the same person finds the entry expired.
#[tokio::test(start_paused = true)]
async fn with_the_keepalive_off_no_ping_is_sent() {
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let policy = RelayPolicy {
        max_pings: 0,
        ..RelayPolicy::default()
    };
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone(), policy),
        ResumedHistory::default(),
    );
    session.turn("hello").await;
    for n in 1..=4 {
        session.away(Duration::from_secs(400)).await;
        assert!(ends_well(&session.turn(&format!("back {n}")).await));
    }
    assert_eq!(journal.actions(Action::Keep), 0);
    assert!(provider.calls().iter().all(|call| !call.request.prewarm));
}

/// A command that is not a prompt (`/context` here) waits for the summary being written instead
/// of cutting it short: only the person's prompt does.
#[tokio::test(start_paused = true)]
async fn a_command_during_the_preparation_waits_for_the_summary() {
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone(), RelayPolicy::default()),
        ResumedHistory::default(),
    );
    habitual_absentee(&mut session, &provider, true).await;
    provider.slow_summaries();

    session.away(Duration::from_secs(220)).await;
    assert_eq!(journal.actions(Action::Prepare), 1);
    session.send(Command::Context).await;
    let report = loop {
        match session.events.recv().await.unwrap() {
            Event::Context { report, .. } => break report,
            _ => continue,
        }
    };
    assert_eq!(report.cache.relays_lost.count, 0, "nothing was cut short");
    assert_eq!(
        provider.summaries(),
        1,
        "the summary came before the answer"
    );

    session.away(AWAY).await;
    let events = session.turn("back late").await;
    assert_eq!(
        chapters(&events).len(),
        1,
        "the summary was kept: {events:?}"
    );
}

/// A change of effort during the wait keeps the summary: the effort travels after the prefix.
#[tokio::test(start_paused = true)]
async fn a_change_of_effort_during_the_wait_keeps_the_summary() {
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let mut session = Harness::open(
        &core(provider.clone(), journal.clone(), RelayPolicy::default()),
        ResumedHistory::default(),
    );
    habitual_absentee(&mut session, &provider, true).await;
    session.away(Duration::from_secs(250)).await;
    assert_eq!(provider.summaries(), 1);
    session
        .send(Command::Effort {
            effort: tmrw_provider::Effort::High,
        })
        .await;
    session.away(AWAY).await;
    let events = session.turn("back with more effort").await;
    assert_eq!(chapters(&events).len(), 1, "{events:?}");
}

fn blocking_pre_compact(dir: &std::path::Path) -> tmrw_hooks::Hooks {
    let settings = serde_json::json!({"hooks": {"PreCompact": [{"hooks": [
        {"command": "echo 'not now' >&2; exit 2"}
    ]}]}});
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

#[tokio::test(start_paused = true)]
async fn a_pre_compact_hook_that_blocks_keeps_the_whole_conversation_at_the_return() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Cached::new();
    let journal = Arc::new(RecordingJournal::default());
    let core = core(provider.clone(), journal.clone(), RelayPolicy::default())
        .with_hooks(blocking_pre_compact(dir.path()));
    let mut session = Harness::open(&core, ResumedHistory::default());
    habitual_absentee(&mut session, &provider, true).await;
    session.away(Duration::from_secs(250)).await;
    assert_eq!(provider.summaries(), 1);
    session.away(AWAY).await;
    // The hook is a real process: the clock runs while it does.
    tokio::time::resume();

    let events = session.turn("and now the next step").await;
    assert!(ends_well(&events), "{:?}", events.last());
    assert!(chapters(&events).is_empty(), "{events:?}");
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::HookWarning { message, .. }
                if message.starts_with("PreCompact hook blocked the compaction")
        )),
        "{events:?}"
    );
    assert_eq!(journal.chapters(), 0);
}
