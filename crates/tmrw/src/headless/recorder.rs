//! Wraps the provider to see what `tmrw-core` keeps private: the exact messages of the
//! conversation (for the journal and the `assistant` lines) and the number of model calls
//! (for `--max-turns`). With a journal it also writes each message the moment it exists: the prompt
//! and the tool results before the model call they belong to, an assistant message as soon as it is
//! complete and so before any of its tools starts. A process killed at any point then leaves a
//! journal that holds everything the model was shown or said.
//!
//! What goes to the model is the conversation passed through [`tmrw_store::repair`]; the journal
//! keeps the messages as the core produced them.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::stream::{self, BoxStream};
use tmrw_provider::{
    AccountSwitch, ContentBlock, ErrorKind, Message, Provider, ProviderError, Request, StopReason,
    StreamEvent, Usage,
};
use tmrw_store::Journal;

/// Message of the error that `--max-turns` raises in place of the next model call. The core ends
/// the turn with it, leaving the history valid, and the run loop turns it into `error_max_turns`.
pub const MAX_TURNS: &str = "Reached the maximum number of turns";

pub struct Recorder {
    inner: Arc<dyn Provider>,
    max_turns: Option<u32>,
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    /// How many messages of the conversation were already recorded.
    seen: usize,
    calls: u32,
    api_time: Duration,
    usage: Usage,
    stop_reason: Option<StopReason>,
    /// Messages not yet written to the journal.
    unjournaled: Vec<Message>,
    /// Where the messages go as they appear, when the recorder owns the journal.
    sink: Option<Sink>,
    /// Why the sink stopped writing, until the host reports it.
    journal_error: Option<String>,
    /// Complete assistant messages not yet printed.
    unprinted: Vec<(Message, Usage)>,
    /// The answer when a web search shaped it, see [`answer_after_search`].
    answer: Option<String>,
}

struct Sink {
    journal: Journal,
    session_id: String,
}

impl State {
    /// Writes the pending messages to the sink. After a failure it writes nothing more.
    fn flush(&mut self) {
        let Some(sink) = &self.sink else { return };
        let pending = std::mem::take(&mut self.unjournaled);
        if self.journal_error.is_some() {
            return;
        }
        let failure = pending
            .iter()
            .find_map(|message| sink.journal.append(&sink.session_id, message).err());
        self.journal_error = failure.map(|error| error.to_string());
    }
}

/// What the run cost so far, summed over its model calls.
pub struct Stats {
    pub calls: u32,
    pub api_time: Duration,
    pub usage: Usage,
    pub stop_reason: Option<StopReason>,
    /// The final text of a run that searched the web, where the streamed text would also hold
    /// what the model said before and between the searches.
    pub answer: Option<String>,
}

impl Recorder {
    /// `history` is the length of the messages the core starts with, which are already journaled.
    pub fn new(inner: Arc<dyn Provider>, history: usize, max_turns: Option<u32>) -> Arc<Self> {
        Self::build(inner, history, max_turns, None)
    }

    /// Like [`Recorder::new`], but writes every message to `journal` under `session_id` as it
    /// appears, so that [`Recorder::take_unjournaled`] has nothing left to return.
    pub fn journaled(
        inner: Arc<dyn Provider>,
        history: usize,
        max_turns: Option<u32>,
        journal: Journal,
        session_id: String,
    ) -> Arc<Self> {
        Self::build(
            inner,
            history,
            max_turns,
            Some(Sink {
                journal,
                session_id,
            }),
        )
    }

    fn build(
        inner: Arc<dyn Provider>,
        history: usize,
        max_turns: Option<u32>,
        sink: Option<Sink>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner,
            max_turns,
            state: Arc::new(Mutex::new(State {
                seen: history,
                sink,
                ..State::default()
            })),
        })
    }

    /// Writes an account switch under the session. A failure is reported like any journal error.
    pub fn record_account_switch(&self, switch: &AccountSwitch) {
        let mut state = self.state.lock().unwrap();
        if state.journal_error.is_some() {
            return;
        }
        let Some(sink) = &state.sink else { return };
        let failure = sink
            .journal
            .record_account_switch(&sink.session_id, switch)
            .err();
        state.journal_error = failure.map(|error| error.to_string());
    }

    /// Why the journal stopped recording, once.
    pub fn take_journal_error(&self) -> Option<String> {
        self.state.lock().unwrap().journal_error.take()
    }

    pub fn take_unjournaled(&self) -> Vec<Message> {
        std::mem::take(&mut self.state.lock().unwrap().unjournaled)
    }

    /// The completed assistant messages up to the one holding the `tool_use` `until`, or all of
    /// them for `None`. The core runs ahead of its consumer, so a message belongs to the event
    /// being handled only by its tool call id, not by when it was recorded.
    pub fn take_unprinted(&self, until: Option<&str>) -> Vec<(Message, Usage)> {
        let mut state = self.state.lock().unwrap();
        let Some(id) = until else {
            return std::mem::take(&mut state.unprinted);
        };
        let holds = |message: &Message| {
            message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolUse { id: block_id, .. } if block_id == id))
        };
        match state
            .unprinted
            .iter()
            .position(|(message, _)| holds(message))
        {
            Some(at) => state.unprinted.drain(..=at).collect(),
            None => Vec::new(),
        }
    }

    pub fn stats(&self) -> Stats {
        let state = self.state.lock().unwrap();
        Stats {
            calls: state.calls,
            api_time: state.api_time,
            usage: state.usage,
            stop_reason: state.stop_reason.clone(),
            answer: state.answer.clone(),
        }
    }
}

impl Provider for Recorder {
    fn stream(
        &self,
        mut request: Request,
    ) -> BoxStream<'static, Result<StreamEvent, ProviderError>> {
        {
            let mut state = self.state.lock().unwrap();
            let seen = state.seen;
            state.unjournaled.extend(
                request.messages[seen.min(request.messages.len())..]
                    .iter()
                    .cloned(),
            );
            state.seen = request.messages.len();
            state.flush();
            if self.max_turns.is_some_and(|max| state.calls >= max) {
                return stream::once(async {
                    Err(ProviderError {
                        kind: ErrorKind::InvalidRequest,
                        message: MAX_TURNS.into(),
                    })
                })
                .boxed();
            }
            state.calls += 1;
        }
        request.messages = tmrw_store::repair(&request.messages);
        let started = Instant::now();
        let state = self.state.clone();
        self.inner
            .stream(request)
            .inspect(move |item| {
                if let Ok(StreamEvent::MessageDone {
                    message,
                    usage,
                    stop_reason,
                }) = item
                {
                    let mut state = state.lock().unwrap();
                    state.answer = answer_after_search(
                        message,
                        state.stop_reason.as_ref() == Some(&StopReason::PauseTurn),
                    );
                    state.api_time += started.elapsed();
                    state.usage = state.usage + *usage;
                    state.stop_reason = Some(stop_reason.clone());
                    state.unjournaled.push(message.clone());
                    state.unprinted.push((message.clone(), *usage));
                    state.seen += 1;
                    state.flush();
                }
            })
            .boxed()
    }
}

/// A search is a server tool: no `ToolCall` event separates the model's commentary from its
/// answer, so the answer is the text after the last search result of the message. After a
/// `pause_turn` the message continues the paused one, whose text was only commentary.
fn answer_after_search(message: &Message, resumed: bool) -> Option<String> {
    let after = message
        .content
        .iter()
        .rposition(|block| matches!(block, ContentBlock::WebSearchToolResult { .. }))
        .map_or(0, |at| at + 1);
    let searched = after > 0;
    (searched || resumed).then(|| {
        message.content[after..]
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    })
}
