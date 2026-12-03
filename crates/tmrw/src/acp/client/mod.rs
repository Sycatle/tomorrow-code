//! tmrw as an ACP client (ADR 0011): Claude Code and Codex run the turns of a session behind
//! their ACP adapters, under the policy of tmrw. The adapter is found in the `PATH` or in the
//! command of `executors`, never downloaded; when it is missing or fails `initialize`, the
//! executor falls back to its headless mode, and says so.

mod confine;
mod headless;
mod session;

use std::sync::Arc;

use serde_json::{Map, Value};
use tmrw_core::{Executor, ExecutorFactory, ExecutorSpec};

pub use confine::Confine;
pub use session::Authority;

/// Opens the executors a session can name, each in the sandbox of tmrw.
pub struct Executors {
    settings: Map<String, Value>,
    confine: Arc<Confine>,
    authority: Arc<dyn Authority>,
}

impl Executors {
    pub fn new(
        settings: Map<String, Value>,
        confine: Confine,
        authority: Arc<dyn Authority>,
    ) -> Self {
        Self {
            settings,
            confine: Arc::new(confine),
            authority,
        }
    }
}

impl ExecutorFactory for Executors {
    fn open(&self, executor: &str, model: &str) -> Result<Box<dyn Executor>, String> {
        let spec = ExecutorSpec::from_settings(&self.settings, executor);
        let target = Target {
            name: executor.to_owned(),
            model: model.to_owned(),
            spec,
        };
        Ok(Box::new(session::Delegate::new(
            target,
            self.confine.clone(),
            self.authority.clone(),
        )))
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
