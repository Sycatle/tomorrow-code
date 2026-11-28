//! Core tools, MCP client (rmcp), code mode (rquickjs), lazy LSP, shadow git (ADR 0005, 0007).
//!
//! The core tools carry Claude Code's names and input schemas. Read, Edit and Write share one
//! [`FileState`] per session.

mod bash;
mod edit;
mod files;
mod glob;
mod grep;
mod read;
mod todo;
mod walk;
mod webfetch;
mod write;

use std::path::PathBuf;

use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tmrw_provider::ToolSpec;

pub use bash::Bash;
pub use edit::Edit;
pub use files::FileState;
pub use glob::Glob;
pub use grep::Grep;
pub use read::Read;
pub use todo::{Todo, TodoList, TodoStatus, TodoWrite};
pub use webfetch::WebFetch;
pub use write::Write;

/// `Ok` is the content of a successful `tool_result`, `Err` the content of one with `is_error`.
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>>;
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Box<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read, Grep, Glob and Bash, run in `cwd`.
    pub fn core(cwd: impl Into<PathBuf>) -> Self {
        let cwd = cwd.into();
        let mut registry = Self::new();
        registry.register(Read::new(FileState::default()));
        registry.register(Grep::new(cwd.clone()));
        registry.register(Glob::new(cwd.clone()));
        registry.register(Bash::new(cwd));
        registry
    }

    pub fn register(&mut self, tool: impl Tool + 'static) {
        self.tools.push(Box::new(tool));
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|tool| tool.spec()).collect()
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools
            .iter()
            .map(|tool| tool.as_ref())
            .find(|tool| tool.spec().name == name)
    }
}

fn parse_input<T: DeserializeOwned>(tool: &str, input: Value) -> Result<T, String> {
    serde_json::from_value(input).map_err(|err| format!("Invalid input for {tool}: {err}"))
}
