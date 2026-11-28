//! Subagent sessions: the child sessions that the `Task` tool launches (ADR 0005, 0008).
//!
//! A subagent is an ordinary session with a history of its own (its prompt and nothing else), run
//! for one turn by the same loop as the main conversation. The host opens and journals it.

use std::sync::{Arc, OnceLock, Weak};

use tmrw_provider::{ANTHROPIC, ContentBlock, Effort, ErrorKind, Message, Provider, Role, route};
use tmrw_tools::{Background, MAX_DEPTH, Started, SubagentRun, SubagentRunner, Tool, ToolRegistry};
use tokio::sync::mpsc;

use crate::agent::{AgentConfig, Session};
use crate::{Event, SessionId};

/// What the core needs from its host to run a subagent.
pub trait SubagentHost: Send + Sync {
    /// A new registry of the tools every session has, without `Task` and `ToolSearch` (the
    /// registry adds them), with the deferred tools of MCP servers. It is built for each
    /// subagent so that its state (todo list, files read) is its own, and it must list the tools
    /// in the same order as the main conversation's.
    fn tools(&self) -> ToolRegistry;

    /// The effort the user asked for; subagents without one use the default of their model's
    /// family.
    fn effort(&self) -> Option<Effort> {
        None
    }

    /// Opens the session of a subagent, journaled under `run.parent`.
    fn open(&self, run: &SubagentRun) -> Result<Child, String>;
}

pub struct Child {
    pub id: String,
    /// Wraps the real provider: the host sees the messages of the subagent through it.
    pub provider: Arc<dyn Provider>,
    pub system: String,
    /// Called once when the subagent ends, whatever the way: the host journals what is left.
    pub finish: Box<dyn FnOnce() + Send>,
}

pub struct Subagents {
    host: Arc<dyn SubagentHost>,
    background: Arc<Background>,
    /// Held weakly: the main registry owns `Task`, which owns this runner.
    task: OnceLock<Weak<dyn Tool>>,
}

impl Subagents {
    pub fn new(host: Arc<dyn SubagentHost>, background: Arc<Background>) -> Arc<Self> {
        Arc::new(Self {
            host,
            background,
            task: OnceLock::new(),
        })
    }

    /// The `Task` tool that subagents get as well, until they reach [`MAX_DEPTH`].
    pub fn install(&self, task: &Arc<dyn Tool>) {
        // Installing twice keeps the first tool.
        let _ = self.task.set(Arc::downgrade(task));
    }

    fn registry(&self, run: &SubagentRun, depth: u32, deferred_tools: bool) -> ToolRegistry {
        let mut tools = self.host.tools();
        if depth < MAX_DEPTH
            && let Some(task) = self.task.get().and_then(Weak::upgrade)
        {
            tools.register_shared(task);
        }
        tools.retain(|name| run.agent.allows(name));
        // After the filter: a subagent that keeps an MCP tool can always search for it.
        tools.enable_tool_search(deferred_tools);
        tools.set_background(self.background.clone());
        tools
    }
}

impl SubagentRunner for Subagents {
    fn start(&self, run: SubagentRun) -> Result<Started, String> {
        let child = self.host.open(&run)?;
        let depth = run.parent.depth + 1;
        let model = resolve_model(run.agent.model.as_deref(), &run.parent.model);
        let capabilities = child.provider.capabilities(&model);
        let config = Arc::new(AgentConfig {
            tools: self.registry(&run, depth, capabilities.deferred_tools),
            provider: child.provider,
            effort: self.host.effort().or(tmrw_context::profile(&model).effort),
            model,
            system: child.system,
            allowed_tools: None,
        });
        let id = child.id;
        let finish = Finish(Some(child.finish));
        let (events, mut sink) = mpsc::channel(1);
        let mut session = Session {
            id: SessionId(id.clone()),
            config,
            events,
            history: vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: run.prompt }],
            }],
            depth,
        };
        let report = Box::pin(async move {
            // Nobody follows the events of a subagent: the parent only gets the report.
            tokio::spawn(async move { while sink.recv().await.is_some() {} });
            let outcome = session.run_turn().await;
            drop(finish);
            let text = last_text(&session.history);
            match outcome {
                Ok(Event::TurnEnd { .. }) => Ok(text),
                Ok(Event::Error { kind, message, .. }) => Err(api_error(kind, &message, &text)),
                _ => Err("The agent stopped before it finished its task.".into()),
            }
        });
        Ok(Started { id, report })
    }
}

/// Runs the host's `finish` when dropped, so that an interrupted subagent is journaled too.
struct Finish(Option<Box<dyn FnOnce() + Send>>);

impl Drop for Finish {
    fn drop(&mut self) {
        if let Some(finish) = self.0.take() {
            finish();
        }
    }
}

/// `inherit` and no model use the model of the session that launched the subagent, which for a
/// nested one is the spawning subagent's. The Claude aliases name Claude models: under another
/// family they inherit too, as that family has no model of these names.
fn resolve_model(model: Option<&str>, parent: &str) -> String {
    let claude = route(parent) == ANTHROPIC;
    match model.map(str::trim) {
        None | Some("" | "inherit") => parent.into(),
        Some("haiku" | "sonnet" | "opus") if !claude => parent.into(),
        Some("haiku") => "claude-haiku-4-5".into(),
        Some("sonnet") => "claude-sonnet-4-5".into(),
        Some("opus") => "claude-opus-4-5".into(),
        Some(other) => other.into(),
    }
}

/// The text of the last assistant message: the report of the subagent.
fn last_text(history: &[Message]) -> String {
    history
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant)
        .map(|message| {
            message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn api_error(kind: ErrorKind, message: &str, partial: &str) -> String {
    let error = format!("Agent terminated early due to an API error ({kind:?}): {message}");
    if partial.trim().is_empty() {
        return error;
    }
    format!("{error}\n\nThe agent did not finish its task. What it had written:\n{partial}")
}

#[cfg(test)]
mod tests {
    use super::resolve_model;

    #[test]
    fn claude_aliases_resolve_under_claude_and_inherit_under_gpt() {
        assert_eq!(
            resolve_model(Some("haiku"), "claude-opus-4-5"),
            "claude-haiku-4-5"
        );
        assert_eq!(resolve_model(Some("haiku"), "gpt-5.5"), "gpt-5.5");
        assert_eq!(
            resolve_model(Some("haiku"), "gemini-2.5-pro"),
            "gemini-2.5-pro"
        );
        // A Claude model behind an endpoint cannot reach the Anthropic alias.
        assert_eq!(
            resolve_model(Some("haiku"), "openrouter/anthropic/claude-sonnet-4.5"),
            "openrouter/anthropic/claude-sonnet-4.5"
        );
        assert_eq!(resolve_model(Some("inherit"), "gpt-5.5"), "gpt-5.5");
        assert_eq!(resolve_model(None, "gpt-5.5"), "gpt-5.5");
        assert_eq!(
            resolve_model(Some("gpt-5-mini"), "claude-opus-4-5"),
            "gpt-5-mini"
        );
    }
}
