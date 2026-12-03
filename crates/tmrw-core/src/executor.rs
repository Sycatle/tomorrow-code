//! Who runs the turn of a session: the native engine, or an external executor (Claude Code,
//! Codex) behind the same commands and events. A model named `claude-code/<model>` or
//! `codex/<model>` goes to the executor of that name; the prefixes are reserved.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tmrw_provider::{ContentBlock, Message, Role, StopReason, Usage};
use tmrw_tools::Approver;
use tokio::sync::mpsc;

use crate::agent::Closed;
use crate::queue::PromptQueue;
use crate::{Event, SessionId};

/// The prefixes of models that name an executor, not an endpoint.
pub const RESERVED: [&str; 2] = ["claude-code", "codex"];

/// `claude-code/sonnet` gives `("claude-code", "sonnet")`; `None` for a model of the engine.
pub fn executor_of(model: &str) -> Option<(&str, &str)> {
    let (name, rest) = model.split_once('/')?;
    RESERVED.contains(&name).then_some((name, rest))
}

/// How the adapter of an executor is started (`executors` in `tmrw.jsonc`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutorSpec {
    /// The command of the adapter; `None` takes the default one, looked up in the `PATH`.
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl ExecutorSpec {
    /// The spec of `name` among the `executors` of the settings; the default one when absent.
    /// A malformed entry is the default one too.
    pub fn from_settings(executors: &Map<String, Value>, name: &str) -> Self {
        executors
            .get(name)
            .and_then(|spec| serde_json::from_value(spec.clone()).ok())
            .unwrap_or_default()
    }

    /// The command to run: the configured one, or the adapter the executor is known by.
    pub fn command(&self, name: &str) -> String {
        self.command.clone().unwrap_or_else(|| match name {
            "claude-code" => "claude-agent-acp".into(),
            _ => "codex-acp".into(),
        })
    }
}

/// How a turn of an executor ended.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutorEnd {
    pub stop_reason: StopReason,
    pub usage: Usage,
    /// What the executor says the turn cost, when it says.
    pub cost_usd: Option<f64>,
    /// The turn failed: the executor could not run it.
    pub error: Option<String>,
}

/// What a turn of an executor reaches the session through.
pub trait TurnIo: Send {
    /// A piece of the answer. `false` when nobody listens any more.
    fn text(&mut self, text: String) -> BoxFuture<'_, bool>;
    /// What the person sent meanwhile, to steer the turn: one text each.
    fn steered(&mut self) -> BoxFuture<'_, Vec<String>>;
}

/// An external agent that runs the turns of a session.
pub trait Executor: Send + Sync {
    fn name(&self) -> &str;
    /// Runs one turn on `prompt`. The future is dropped when the turn is interrupted;
    /// [`Executor::interrupt`] then runs before the next turn.
    fn run<'a>(&'a mut self, prompt: String, io: &'a mut dyn TurnIo) -> BoxFuture<'a, ExecutorEnd>;
    /// Cancels what the executor was doing when the turn was cut short.
    fn interrupt(&mut self) {}
}

/// Opens the executor a model names. `Err` is the line shown to the person (what to install).
pub trait ExecutorFactory: Send + Sync {
    /// `approver` is the desk of the session: the calls the executor asks permission for go to it.
    fn open(
        &self,
        executor: &str,
        model: &str,
        approver: Arc<dyn Approver>,
    ) -> Result<Box<dyn Executor>, String>;
}

/// The executor of a session and what its turns need between them.
#[derive(Default)]
pub(crate) struct Delegation {
    factory: Option<Arc<dyn ExecutorFactory>>,
    approver: Option<Arc<dyn Approver>>,
    open: Option<Box<dyn Executor>>,
    /// The prompt of the turn to come, set when it is recorded.
    prompt: String,
    /// A turn was started and not finished: it was cut short.
    busy: bool,
}

impl Delegation {
    pub(crate) fn new(
        factory: Option<Arc<dyn ExecutorFactory>>,
        approver: Arc<dyn Approver>,
    ) -> Self {
        Self {
            factory,
            approver: Some(approver),
            open: None,
            prompt: String::new(),
            busy: false,
        }
    }

    pub(crate) fn prompted(&mut self, text: &str) {
        self.prompt = text.to_owned();
    }

    /// Whether `model` goes to an executor and this session can open it.
    pub(crate) fn takes(&self, model: &str) -> bool {
        self.factory.is_some() && executor_of(model).is_some()
    }

    /// Runs the turn of `model` on the executor it names. The events of the turn go to `events`;
    /// the answer is returned for the conversation to keep.
    pub(crate) async fn turn(
        &mut self,
        id: &SessionId,
        model: &str,
        events: &mpsc::Sender<Event>,
        prompts: &PromptQueue,
    ) -> Result<Result<(ExecutorEnd, String), String>, Closed> {
        let Some((name, rest)) = executor_of(model) else {
            return Ok(Err(format!("'{model}' does not name an executor")));
        };
        if self.open.as_ref().is_none_or(|open| open.name() != name) {
            let Some(factory) = &self.factory else {
                return Ok(Err(format!("no executor can run '{model}'")));
            };
            let Some(approver) = self.approver.clone() else {
                return Ok(Err(format!("no one can answer for '{model}'")));
            };
            match factory.open(name, rest, approver) {
                Ok(open) => self.open = Some(open),
                Err(line) => return Ok(Err(line)),
            }
        }
        let executor = self.open.as_mut().expect("opened above");
        if std::mem::take(&mut self.busy) {
            executor.interrupt();
        }
        let started = Event::ExecutorTurn {
            session_id: id.clone(),
            executor: name.to_owned(),
            model: rest.to_owned(),
            cost_usd: None,
        };
        events.send(started).await.map_err(|_| Closed)?;
        let mut io = Relay {
            id,
            events,
            prompts,
            text: String::new(),
        };
        self.busy = true;
        let end = executor
            .run(std::mem::take(&mut self.prompt), &mut io)
            .await;
        self.busy = false;
        if let Some(cost_usd) = end.cost_usd {
            let event = Event::ExecutorTurn {
                session_id: id.clone(),
                executor: name.to_owned(),
                model: rest.to_owned(),
                cost_usd: Some(cost_usd),
            };
            events.send(event).await.map_err(|_| Closed)?;
        }
        Ok(Ok((end, io.text)))
    }
}

/// The text of the answer goes out as the deltas of the engine.
struct Relay<'a> {
    id: &'a SessionId,
    events: &'a mpsc::Sender<Event>,
    prompts: &'a PromptQueue,
    text: String,
}

impl TurnIo for Relay<'_> {
    fn text(&mut self, text: String) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            self.text.push_str(&text);
            let event = Event::TextDelta {
                session_id: self.id.clone(),
                text,
            };
            self.events.send(event).await.is_ok()
        })
    }

    fn steered(&mut self) -> BoxFuture<'_, Vec<String>> {
        Box::pin(async move {
            let Ok(blocks) = self.prompts.steer().await else {
                return Vec::new();
            };
            blocks
                .into_iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text, .. } => Some(text),
                    _ => None,
                })
                .collect()
        })
    }
}

/// The message the conversation keeps of what an executor answered.
pub(crate) fn answer(text: String) -> Option<Message> {
    (!text.is_empty()).then(|| Message {
        role: Role::Assistant,
        content: vec![ContentBlock::text(text)],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An executor that answers with what it was asked.
    struct Echo;

    impl Executor for Echo {
        fn name(&self) -> &str {
            "codex"
        }

        fn run<'a>(
            &'a mut self,
            prompt: String,
            io: &'a mut dyn TurnIo,
        ) -> BoxFuture<'a, ExecutorEnd> {
            Box::pin(async move {
                io.text(prompt).await;
                ExecutorEnd {
                    stop_reason: StopReason::EndTurn,
                    usage: Usage::default(),
                    cost_usd: None,
                    error: None,
                }
            })
        }
    }

    struct Factory;

    impl ExecutorFactory for Factory {
        fn open(
            &self,
            _: &str,
            _: &str,
            _: Arc<dyn Approver>,
        ) -> Result<Box<dyn Executor>, String> {
            Ok(Box::new(Echo))
        }
    }

    struct Nobody;

    impl Approver for Nobody {
        fn ask(&self, _: tmrw_tools::Question) -> BoxFuture<'static, tmrw_tools::Answer> {
            Box::pin(async { tmrw_tools::Answer::Deny { instruction: None } })
        }
    }

    #[test]
    fn reserved_prefixes_name_an_executor() {
        assert_eq!(executor_of("codex/gpt-5"), Some(("codex", "gpt-5")));
        assert_eq!(executor_of("ollama/qwen3:8b"), None);
        assert!(
            Delegation::new(Some(Arc::new(Factory)), Arc::new(Nobody)).takes("claude-code/sonnet")
        );
        assert!(!Delegation::default().takes("claude-code/sonnet"));
    }
}
