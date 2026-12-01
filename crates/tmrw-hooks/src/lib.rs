//! Hooks at the exact protocol of Claude Code (ADR 0005): the `hooks` of the settings files,
//! their matchers and `if` conditions, their handlers, and what the answers of the hooks of one
//! event decide together.
//!
//! A hook runs with the user's own rights, out of the sandbox, as in Claude Code: whoever
//! assembles the hooks decides which settings files are trusted to define them.

mod command;
mod config;
mod event;
mod handler;
mod matcher;
mod outcome;
mod reply;
mod spill;
mod update;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value};
use tmrw_policy::Policy;

pub use config::{HookSet, Origin};
pub use event::HookEvent;
pub use outcome::{Outcome, RequestVerdict, ToolVerdict};
pub use update::{PermissionUpdate, RuleBehavior};

use config::{Hook, Mode};
use handler::{Launch, Response};
use spill::Spill;

/// Where the hooks of a session run.
#[derive(Debug, Clone)]
pub struct HookEnv {
    /// The working directory of the hooks.
    pub cwd: PathBuf,
    /// `CLAUDE_PROJECT_DIR`: the project root the session started in.
    pub project_dir: PathBuf,
    /// Where an output over the cap is saved.
    pub spill_dir: PathBuf,
}

/// What every hook input carries about the session.
#[derive(Debug, Clone, Default)]
pub struct Common {
    pub session_id: String,
    pub transcript_path: Option<PathBuf>,
    pub cwd: PathBuf,
    /// `default`, `plan`, `acceptEdits`, `auto`, `dontAsk` or `bypassPermissions`.
    pub permission_mode: Option<String>,
}

/// One occurrence of an event: its input JSON, the value its matchers filter, and the call its
/// `if` conditions look at.
#[derive(Debug, Clone)]
pub struct Fire {
    event: HookEvent,
    target: Option<String>,
    call: Option<(String, Value)>,
    input: Map<String, Value>,
}

impl Fire {
    /// The input with its common fields and `hook_event_name`.
    pub fn new(event: HookEvent, common: &Common) -> Self {
        let mut input = Map::new();
        input.insert("session_id".into(), common.session_id.clone().into());
        input.insert(
            "transcript_path".into(),
            common
                .transcript_path
                .as_ref()
                .map_or_else(String::new, |path| path.display().to_string())
                .into(),
        );
        input.insert("cwd".into(), common.cwd.display().to_string().into());
        if let Some(mode) = &common.permission_mode {
            input.insert("permission_mode".into(), mode.clone().into());
        }
        input.insert("hook_event_name".into(), event.name().into());
        Self {
            event,
            target: None,
            call: None,
            input,
        }
    }

    /// The value the matchers of the event filter: the source of a session, the type of a
    /// notification...
    pub fn target(mut self, value: impl Into<String>) -> Self {
        self.target = Some(value.into());
        self
    }

    /// A tool event: `tool_name` and `tool_input`, which the matchers and `if` conditions read.
    pub fn tool_call(mut self, tool: &str, input: &Value) -> Self {
        self.input.insert("tool_name".into(), tool.into());
        self.input.insert("tool_input".into(), input.clone());
        self.target = Some(tool.to_owned());
        self.call = Some((tool.to_owned(), input.clone()));
        self
    }

    /// Adds a field of the event's own input.
    pub fn field(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.input.insert(key.to_owned(), value.into());
        self
    }

    /// `PreToolUse:Bash`, `SessionStart:startup`, `Stop`.
    fn name(&self) -> String {
        match &self.target {
            Some(target) => format!("{}:{target}", self.event.name()),
            None => self.event.name().to_owned(),
        }
    }
}

struct Engine {
    set: HookSet,
    /// Evaluates the `if` conditions in the workspace of the session.
    conditions: Policy,
    launch: Launch,
    spill: Spill,
}

/// The hooks of a session. Cheap to clone; the default has none.
#[derive(Clone, Default)]
pub struct Hooks(Option<Arc<Engine>>);

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Hooks").field(&self.0.is_some()).finish()
    }
}

impl Hooks {
    /// `conditions` is a policy of the session's workspace: the `if` fields are permission rules.
    /// A set that `disableAllHooks` turns off, or that holds no hook, runs nothing.
    pub fn new(set: HookSet, env: HookEnv, conditions: Policy) -> Self {
        if set.disabled() || set.is_empty() {
            return Self::default();
        }
        let launch = Launch {
            cwd: env.cwd,
            env: vec![(
                "CLAUDE_PROJECT_DIR".into(),
                env.project_dir.display().to_string(),
            )],
        };
        Self(Some(Arc::new(Engine {
            set,
            conditions,
            launch,
            spill: Spill::new(env.spill_dir),
        })))
    }

    /// Whether some hook is configured for `event`: when none is, firing it costs nothing and
    /// its input need not be built.
    pub fn listens(&self, event: HookEvent) -> bool {
        self.0
            .as_ref()
            .is_some_and(|engine| engine.set.groups().iter().any(|group| group.event == event))
    }

    /// Runs the hooks that `fire` matches, all at once, and reads their answers in the order of
    /// the configuration.
    pub async fn fire(&self, fire: Fire) -> Outcome {
        let mut outcome = Outcome::new(fire.name());
        let Some(engine) = &self.0 else {
            return outcome;
        };
        let hooks = engine.matching(&fire);
        if hooks.is_empty() {
            return outcome;
        }
        let input = Value::Object(fire.input).to_string();
        let event = fire.event;
        let (background, blocking): (Vec<_>, Vec<_>) = hooks
            .into_iter()
            .partition(|hook| hook.mode != Mode::Blocking);
        for hook in background {
            engine.detach(hook, input.clone(), event);
        }
        let runs = blocking.iter().map(|hook| {
            let timeout = hook.timeout.unwrap_or(event.default_timeout());
            let run = hook.handler.run(&input, &engine.launch);
            async move {
                tokio::time::timeout(timeout, run)
                    .await
                    .unwrap_or(Response::TimedOut)
            }
        });
        let responses = futures::future::join_all(runs).await;
        for (hook, response) in blocking.iter().zip(responses) {
            let label = hook.handler.label();
            let block_on_failure = hook.block_on_failure && event.honors_on_failure();
            let reply = reply::read(event, response, label, block_on_failure);
            outcome.absorb(event, label, reply, &engine.spill);
        }
        outcome
    }
}

impl Engine {
    /// The hooks of the groups whose matcher takes the occurrence and whose `if` covers its call.
    /// A handler that several settings files define runs once.
    fn matching(&self, fire: &Fire) -> Vec<Hook> {
        let mut seen = HashSet::new();
        self.set
            .groups()
            .iter()
            .filter(|group| group.event == fire.event)
            .filter(|group| group.matcher.matches(fire.target.as_deref()))
            .flat_map(|group| group.hooks.iter())
            .filter(|hook| match &hook.condition {
                None => true,
                Some(_) if !fire.event.reads_if() => false,
                Some(rule) => fire
                    .call
                    .as_ref()
                    .is_some_and(|(tool, input)| self.conditions.covers(rule, tool, input)),
            })
            .filter(|hook| {
                let key = match hook.origin {
                    Origin::Settings(_) => {
                        format!("{}\0{:?}", hook.handler.key(), hook.condition)
                    }
                };
                seen.insert(key)
            })
            .cloned()
            .collect()
    }

    /// Starts a background hook: nothing waits for it, and its answer decides nothing. Its
    /// `timeout` still ends it, so that none outlives its welcome.
    fn detach(self: &Arc<Self>, hook: Hook, input: String, event: HookEvent) {
        let engine = self.clone();
        let timeout = hook.timeout.unwrap_or(event.default_timeout());
        tokio::spawn(async move {
            let _ = tokio::time::timeout(timeout, hook.handler.run(&input, &engine.launch)).await;
        });
    }
}

#[cfg(test)]
mod tests;
