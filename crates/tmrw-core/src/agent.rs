use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use futures::{StreamExt, stream};
use serde_json::Value;
use tmrw_provider::{
    ContentBlock, Effort, ErrorKind, Message, Provider, Request, Role, StopReason, StreamEvent,
    ToolContent, Usage,
};
use tmrw_tools::{CALLER, Caller, Finished, ToolRegistry};
use tokio::sync::mpsc;

use crate::{Command, Event, Journal, SessionId, ansi, repair};

const CHANNEL_CAPACITY: usize = 256;
pub(crate) const MAX_TOKENS: u32 = 32_000;
/// How many calls of one turn run at once, among those whose tools allow it.
const MAX_PARALLEL_TOOLS: usize = 10;

/// Message of the error that ends a turn in place of a model call past
/// [`AgentConfig::max_turns`]. The history stays valid.
pub const MAX_TURNS: &str = "Reached the maximum number of turns";

/// Builds the tools of one session: each gets its own state (files read, todo list).
pub type ToolFactory = Arc<dyn Fn() -> ToolRegistry + Send + Sync>;

pub struct AgentConfig {
    pub provider: Arc<dyn Provider>,
    pub tools: ToolFactory,
    pub model: String,
    pub system: String,
    /// Tool names the model may run; `None` allows every registered tool.
    pub allowed_tools: Option<Vec<String>>,
    /// The reasoning effort of every request; the adapter maps it to what the model accepts.
    pub effort: Option<Effort>,
    /// Where each message is written as it appears; `None` keeps the conversation in memory.
    pub journal: Option<Arc<dyn Journal>>,
    /// The model calls a session may make; the next one ends the turn with [`MAX_TURNS`].
    pub max_turns: Option<u32>,
}

/// Opens sessions that share a configuration and nothing else.
#[derive(Clone)]
pub struct Core {
    config: Arc<AgentConfig>,
}

impl Core {
    pub fn new(config: AgentConfig) -> Self {
        Self {
            config: Arc::new(config),
        }
    }

    /// Starts session `id` on the current tokio runtime, from `history` as the journal holds it.
    /// Its channels are its own: a client slow to read its events holds back no other session.
    /// The session stops once the command sender is dropped and its turns are over, or once
    /// nobody receives its events.
    pub fn open(
        &self,
        id: SessionId,
        history: Vec<Message>,
    ) -> (mpsc::Sender<Command>, mpsc::Receiver<Event>) {
        let (command_tx, command_rx) = mpsc::channel(CHANNEL_CAPACITY);
        let (event_tx, event_rx) = mpsc::channel(CHANNEL_CAPACITY);
        let config = &self.config;
        let session = Session {
            id,
            events: event_tx,
            history: repair::folded(history),
            depth: 0,
            tools: (config.tools)(),
            provider: config.provider.clone(),
            model: config.model.clone(),
            system: config.system.clone(),
            effort: config.effort,
            allowed_tools: config.allowed_tools.clone(),
            journal: config.journal.clone(),
            max_turns: config.max_turns,
            calls: 0,
        };
        tokio::spawn(run_session(session, command_rx));
        (command_tx, event_rx)
    }
}

pub(crate) struct Session {
    pub(crate) id: SessionId,
    pub(crate) events: mpsc::Sender<Event>,
    /// The conversation repaired message by message, without the closing results
    /// (`repair::folded`); the journal keeps the messages as they were produced.
    pub(crate) history: Vec<Message>,
    /// 0 for the main conversation, 1 for a subagent of it, and so on.
    pub(crate) depth: u32,
    pub(crate) tools: ToolRegistry,
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) model: String,
    pub(crate) system: String,
    pub(crate) effort: Option<Effort>,
    pub(crate) allowed_tools: Option<Vec<String>>,
    pub(crate) journal: Option<Arc<dyn Journal>>,
    pub(crate) max_turns: Option<u32>,
    /// The model calls made so far.
    pub(crate) calls: u32,
}

/// The event receiver was dropped: nobody listens, so the session stops.
pub(crate) struct Closed;

async fn run_session(mut session: Session, mut commands: mpsc::Receiver<Command>) {
    let mut queued = VecDeque::new();
    let mut commands_open = true;
    loop {
        let text = match queued.pop_front() {
            Some(text) => text,
            None if !commands_open => return,
            None => match commands.recv().await {
                Some(Command::Prompt { text }) => text,
                Some(Command::Interrupt) => continue,
                None => return,
            },
        };
        session
            .record(Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text }],
            })
            .await;

        let outcome = {
            // Dropping the turn cancels what it runs: the model call, the tools, the subagents
            // in the foreground and the commands they started.
            let turn = session.run_turn();
            tokio::pin!(turn);
            loop {
                tokio::select! {
                    outcome = &mut turn => break Some(outcome),
                    command = commands.recv(), if commands_open => match command {
                        Some(Command::Prompt { text }) => queued.push_back(text),
                        Some(Command::Interrupt) => break None,
                        None => commands_open = false,
                    },
                }
            }
        };

        let sent = match outcome {
            Some(Ok(event)) => session.emit(event).await.is_ok(),
            Some(Err(Closed)) => false,
            // Nothing is truncated: the next request answers the calls that never finished, as a
            // resume of the journal would.
            None => session
                .emit(Event::Interrupted {
                    session_id: session.id.clone(),
                })
                .await
                .is_ok(),
        };
        if !sent {
            return;
        }
    }
}

impl Session {
    /// Runs provider calls and tools until the model stops asking for tools. Returns the event
    /// that closes the turn: `TurnEnd` or `Error`.
    pub(crate) async fn run_turn(&mut self) -> Result<Event, Closed> {
        let mut usage = Usage::default();
        loop {
            if self.max_turns.is_some_and(|max| self.calls >= max) {
                return Ok(self.error(ErrorKind::InvalidRequest, MAX_TURNS.into()));
            }
            self.calls += 1;
            let started = Instant::now();
            let mut stream = self.provider.stream(Request {
                model: self.model.clone(),
                system: self.system.clone(),
                messages: self.request_messages(),
                tools: self.tools.specs(),
                max_tokens: MAX_TOKENS,
                effort: self.effort,
                // One conversation is one cache key: its turns share their prefix.
                cache_key: Some(self.id.0.clone()),
            });
            let mut done = None;
            while let Some(item) = stream.next().await {
                match item {
                    Ok(StreamEvent::TextDelta { text }) => {
                        self.emit(Event::TextDelta {
                            session_id: self.id.clone(),
                            text,
                        })
                        .await?
                    }
                    Ok(StreamEvent::ThinkingDelta { text }) => {
                        self.emit(Event::ThinkingDelta {
                            session_id: self.id.clone(),
                            text,
                        })
                        .await?
                    }
                    Ok(StreamEvent::AccountSwitch(switch)) => {
                        if let Some(journal) = &self.journal {
                            journal.account_switch(&self.id, &switch).await;
                        }
                        self.emit(Event::AccountSwitch {
                            session_id: self.id.clone(),
                            switch,
                        })
                        .await?
                    }
                    Ok(StreamEvent::MessageDone {
                        message,
                        usage,
                        stop_reason,
                    }) => done = Some((message, usage, stop_reason)),
                    Err(err) => return Ok(self.error(err.kind, err.message)),
                }
            }
            let Some((message, call_usage, stop_reason)) = done else {
                return Ok(self.error(
                    ErrorKind::Network,
                    "the provider stream ended before the message was complete".into(),
                ));
            };
            let api_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            usage = usage + call_usage;

            let tool_uses = message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolUse { id, name, input } => {
                        Some((id.clone(), name.clone(), input.clone()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            self.record(message.clone()).await;
            self.emit(Event::AssistantMessage {
                session_id: self.id.clone(),
                message,
                usage: call_usage,
                stop_reason: stop_reason.clone(),
                api_ms,
            })
            .await?;
            // A server tool (web search) that ran long: the API gives the turn back, and sending
            // the history as it is, assistant message last, resumes it.
            if stop_reason == StopReason::PauseTurn && tool_uses.is_empty() {
                continue;
            }
            if stop_reason != StopReason::ToolUse || tool_uses.is_empty() {
                // Subagents running in the background belong to this turn: the model gets their
                // results and answers again before the turn ends.
                let finished = match self.tools.background() {
                    Some(background) => background.wait(&self.id.0).await,
                    None => Vec::new(),
                };
                if finished.is_empty() {
                    return Ok(Event::TurnEnd {
                        session_id: self.id.clone(),
                        stop_reason,
                        usage,
                    });
                }
                let content = self.notify(finished).await?;
                self.record(Message {
                    role: Role::User,
                    content,
                })
                .await;
                continue;
            }

            let mut results = self.run_tools(tool_uses).await?;
            // Background results that arrived meanwhile follow the tool results in the same message.
            let finished = match self.tools.background() {
                Some(background) => background.drain(&self.id.0),
                None => Vec::new(),
            };
            results.extend(self.notify(finished).await?);
            self.record(Message {
                role: Role::User,
                content: results,
            })
            .await;
        }
    }

    /// Writes `message` to the journal as it is, adds it to the repaired history and waits until
    /// the journal holds it.
    pub(crate) async fn record(&mut self, message: Message) {
        let written = self
            .journal
            .as_ref()
            .map(|journal| journal.append(&self.id, &message));
        repair::fold(&mut self.history, message);
        if let Some(written) = written {
            written.await;
        }
    }

    /// The history as [`crate::repair`] makes it of the journal.
    fn request_messages(&self) -> Vec<Message> {
        let closing = repair::closing(&self.history);
        let mut messages = Vec::with_capacity(self.history.len() + usize::from(closing.is_some()));
        messages.extend_from_slice(&self.history);
        messages.extend(closing);
        messages
    }

    /// Runs the calls of one message and returns their results, in the order of the calls.
    /// Consecutive calls of tools that allow it run at the same time; any other runs alone.
    async fn run_tools(
        &self,
        calls: Vec<(String, String, Value)>,
    ) -> Result<Vec<ContentBlock>, Closed> {
        let mut results = Vec::with_capacity(calls.len());
        let mut calls = calls.into_iter().peekable();
        while let Some(first) = calls.next() {
            let mut group = vec![first];
            if self.concurrent(&group[0].1) {
                while let Some(next) = calls.next_if(|(_, name, _)| self.concurrent(name)) {
                    group.push(next);
                }
            }
            for (id, name, input) in &group {
                self.emit(Event::ToolCall {
                    session_id: self.id.clone(),
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                })
                .await?;
            }
            let mut outcomes = stream::iter(group)
                .map(|(id, name, input)| async move { (id, self.run_tool(&name, input).await) })
                .buffered(MAX_PARALLEL_TOOLS);
            while let Some((id, result)) = outcomes.next().await {
                // One place for every tool, the MCP ones included: escape sequences never reach
                // the model's context nor the events.
                let (content, is_error) = match result {
                    Ok(content) => (ansi::strip_content(content), false),
                    Err(content) => (ansi::strip_content(content.into()), true),
                };
                self.emit(Event::ToolResult {
                    session_id: self.id.clone(),
                    id: id.clone(),
                    content: content.clone(),
                    is_error,
                })
                .await?;
                results.push(ContentBlock::ToolResult {
                    tool_use_id: id,
                    content,
                    is_error,
                });
            }
        }
        Ok(results)
    }

    fn concurrent(&self, name: &str) -> bool {
        self.tools.get(name).is_some_and(|tool| tool.concurrent())
    }

    /// Tells the host about background subagents that ended, and returns the text blocks that tell
    /// the model.
    async fn notify(&self, finished: Vec<Finished>) -> Result<Vec<ContentBlock>, Closed> {
        let mut blocks = Vec::new();
        for item in finished {
            self.emit(Event::BackgroundResult {
                session_id: self.id.clone(),
                id: item.id.clone(),
                content: item.outcome.clone().unwrap_or_else(|error| error).into(),
                is_error: item.outcome.is_err(),
            })
            .await?;
            blocks.push(ContentBlock::Text {
                text: item.notification(),
            });
        }
        Ok(blocks)
    }

    async fn run_tool(&self, name: &str, input: Value) -> Result<ToolContent, String> {
        let allowed = self
            .allowed_tools
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|entry| entry == name));
        if !allowed {
            return Err(format!(
                "Tool {name} is not allowed in this session (allowedTools). \
                 Use one of the allowed tools or finish without it."
            ));
        }
        let Some(tool) = self.tools.get(name) else {
            return Err(format!("Unknown tool: {name}"));
        };
        let caller = Caller {
            session: self.id.0.clone(),
            model: self.model.clone(),
            depth: self.depth,
        };
        CALLER.scope(caller, tool.call_content(input)).await
    }

    async fn emit(&self, event: Event) -> Result<(), Closed> {
        self.events.send(event).await.map_err(|_| Closed)
    }

    fn error(&self, kind: ErrorKind, message: String) -> Event {
        Event::Error {
            session_id: self.id.clone(),
            kind,
            message,
        }
    }
}
