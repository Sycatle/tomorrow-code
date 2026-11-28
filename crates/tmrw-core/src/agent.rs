use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use futures::StreamExt;
use tmrw_provider::{
    ContentBlock, Effort, ErrorKind, Message, Provider, Request, Role, StopReason, StreamEvent,
    ToolContent, Usage,
};
use tmrw_tools::{CALLER, Caller, Finished, ToolRegistry};
use tokio::sync::mpsc;

use crate::{Command, Event, SessionId, ansi};

const CHANNEL_CAPACITY: usize = 256;
pub(crate) const MAX_TOKENS: u32 = 32_000;

pub struct AgentConfig {
    pub provider: Arc<dyn Provider>,
    pub tools: ToolRegistry,
    pub model: String,
    pub system: String,
    /// Tool names the model may run; `None` allows every registered tool.
    pub allowed_tools: Option<Vec<String>>,
    /// The reasoning effort of every request; the adapter maps it to what the model accepts.
    pub effort: Option<Effort>,
}

/// Starts the core on the current tokio runtime. Sessions are created by their first `Prompt`
/// and run concurrently; the core stops once the command sender is dropped and turns in flight
/// have ended.
pub fn spawn(config: AgentConfig) -> (mpsc::Sender<Command>, mpsc::Receiver<Event>) {
    let (command_tx, mut command_rx) = mpsc::channel::<Command>(CHANNEL_CAPACITY);
    let (event_tx, event_rx) = mpsc::channel(CHANNEL_CAPACITY);
    let config = Arc::new(config);
    tokio::spawn(async move {
        let mut sessions = HashMap::<SessionId, mpsc::Sender<Command>>::new();
        while let Some(command) = command_rx.recv().await {
            let (Command::Resume { session_id, .. }
            | Command::Prompt { session_id, .. }
            | Command::Interrupt { session_id }) = &command;
            let session_id = session_id.clone();
            if !sessions.contains_key(&session_id) {
                if matches!(command, Command::Interrupt { .. }) {
                    continue;
                }
                let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
                tokio::spawn(run_session(
                    Session {
                        id: session_id.clone(),
                        config: config.clone(),
                        events: event_tx.clone(),
                        depth: 0,
                        history: match &command {
                            Command::Resume { history, .. } => history.clone(),
                            _ => Vec::new(),
                        },
                    },
                    rx,
                ));
                sessions.insert(session_id.clone(), tx);
                if matches!(command, Command::Resume { .. }) {
                    continue;
                }
            }
            if sessions[&session_id].send(command).await.is_err() {
                sessions.remove(&session_id);
            }
        }
    });
    (command_tx, event_rx)
}

pub(crate) struct Session {
    pub(crate) id: SessionId,
    pub(crate) config: Arc<AgentConfig>,
    pub(crate) events: mpsc::Sender<Event>,
    pub(crate) history: Vec<Message>,
    /// 0 for the main conversation, 1 for a subagent of it, and so on.
    pub(crate) depth: u32,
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
                Some(Command::Prompt { text, .. }) => text,
                Some(Command::Interrupt { .. } | Command::Resume { .. }) => continue,
                None => return,
            },
        };
        session.history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text }],
        });
        let checkpoint = session.history.len();

        let outcome = {
            let turn = session.run_turn();
            tokio::pin!(turn);
            loop {
                tokio::select! {
                    outcome = &mut turn => break Some(outcome),
                    command = commands.recv(), if commands_open => match command {
                        Some(Command::Prompt { text, .. }) => queued.push_back(text),
                        Some(Command::Interrupt { .. }) => break None,
                        Some(Command::Resume { .. }) => {}
                        None => commands_open = false,
                    },
                }
            }
        };

        let sent = match outcome {
            Some(Ok(event)) => session.events.send(event).await.is_ok(),
            Some(Err(Closed)) => false,
            None => {
                // Drop the unfinished provider call and its tool results, which would leave a
                // `tool_use` without its `tool_result`. Two user messages in a row are valid.
                session.history.truncate(checkpoint);
                session
                    .events
                    .send(Event::Interrupted {
                        session_id: session.id.clone(),
                    })
                    .await
                    .is_ok()
            }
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
            let mut stream = self.config.provider.stream(Request {
                model: self.config.model.clone(),
                system: self.config.system.clone(),
                messages: self.history.clone(),
                tools: self.config.tools.specs(),
                max_tokens: MAX_TOKENS,
                effort: self.config.effort,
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
            self.history.push(message);
            // A server tool (web search) that ran long: the API gives the turn back, and sending
            // the history as it is, assistant message last, resumes it.
            if stop_reason == StopReason::PauseTurn && tool_uses.is_empty() {
                continue;
            }
            if stop_reason != StopReason::ToolUse || tool_uses.is_empty() {
                // Subagents running in the background belong to this turn: the model gets their
                // results and answers again before the turn ends.
                let finished = match self.config.tools.background() {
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
                self.history.push(Message {
                    role: Role::User,
                    content,
                });
                continue;
            }

            let mut results = Vec::new();
            for (id, name, input) in tool_uses {
                self.emit(Event::ToolCall {
                    session_id: self.id.clone(),
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                })
                .await?;
                let result = self.run_tool(&name, input).await;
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
            // Background results that arrived meanwhile follow the tool results in the same message.
            let finished = match self.config.tools.background() {
                Some(background) => background.drain(&self.id.0),
                None => Vec::new(),
            };
            results.extend(self.notify(finished).await?);
            self.history.push(Message {
                role: Role::User,
                content: results,
            });
        }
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

    async fn run_tool(&self, name: &str, input: serde_json::Value) -> Result<ToolContent, String> {
        let allowed = self
            .config
            .allowed_tools
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|entry| entry == name));
        if !allowed {
            return Err(format!(
                "Tool {name} is not allowed in this session (allowedTools). \
                 Use one of the allowed tools or finish without it."
            ));
        }
        let Some(tool) = self.config.tools.get(name) else {
            return Err(format!("Unknown tool: {name}"));
        };
        let caller = Caller {
            session: self.id.0.clone(),
            model: self.config.model.clone(),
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
