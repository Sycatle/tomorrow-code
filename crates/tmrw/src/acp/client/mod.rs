//! tmrw as an ACP client (ADR 0011): Claude Code and Codex run the turns of a session behind
//! their ACP adapters, under the policy of tmrw. The adapter is found in the `PATH` or in the
//! command of `executors`, never downloaded; when it is missing or fails `initialize`, the
//! executor falls back to its headless mode, and says so.

mod confine;
mod headless;
mod session;

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Map, Value};
use tmrw_core::{Executor, ExecutorFactory, ExecutorSpec};
use tmrw_sandbox::Sandbox;
use tmrw_tools::{Answer, Approver, Question, Topic};

pub use confine::Confine;
pub use session::Authority;

/// Opens the executors a session can name, each in the sandbox of tmrw, its permission requests
/// going to the approver of the session.
pub struct Executors {
    settings: Map<String, Value>,
    sandbox: Option<Arc<Sandbox>>,
    cwd: PathBuf,
}

impl Executors {
    pub fn new(settings: Map<String, Value>, sandbox: Option<Arc<Sandbox>>, cwd: PathBuf) -> Self {
        Self {
            settings,
            sandbox,
            cwd,
        }
    }
}

impl ExecutorFactory for Executors {
    fn open(
        &self,
        executor: &str,
        model: &str,
        approver: Arc<dyn Approver>,
    ) -> Result<Box<dyn Executor>, String> {
        let spec = ExecutorSpec::from_settings(&self.settings, executor);
        let target = Target {
            name: executor.to_owned(),
            model: model.to_owned(),
            spec,
        };
        let confine = Confine::new(self.sandbox.clone(), self.cwd.clone(), None);
        Ok(Box::new(session::Delegate::new(
            target,
            Arc::new(confine),
            Arc::new(Asking { approver }),
        )))
    }
}

/// The permission requests of an executor put to the approver of the session: its rules, its
/// hooks, then the person or the inbox.
struct Asking {
    approver: Arc<dyn Approver>,
}

impl Authority for Asking {
    fn permit(&self, call: Value) -> BoxFuture<'static, bool> {
        let text = |key: &str| call[key].as_str().unwrap_or_default().to_owned();
        let title = text("title");
        let question = Question {
            tool: match text("kind").as_str() {
                "" => title.clone(),
                kind => kind.to_owned(),
            },
            agent: None,
            topic: Topic::Call {
                summary: title,
                reason: "an executor asks to make this call".to_owned(),
                rule: None,
                caution: None,
            },
        };
        let answer = self.approver.ask(question);
        Box::pin(async move { matches!(answer.await, Answer::Allow | Answer::Edited { .. }) })
    }
}

/// The executor a model names, with how its adapter starts.
pub(crate) struct Target {
    pub name: String,
    pub model: String,
    pub spec: ExecutorSpec,
}

impl Target {
    /// What to install when the adapter is missing.
    pub(crate) fn install(&self) -> String {
        let command = self.spec.command(&self.name);
        let package = match self.name.as_str() {
            "claude-code" => "@zed-industries/claude-agent-acp",
            _ => "@zed-industries/codex-acp",
        };
        format!("'{command}' not found: install it with `npm install -g {package}`")
    }
}
