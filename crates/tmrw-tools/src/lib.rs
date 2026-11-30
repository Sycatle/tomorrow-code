//! Core tools, MCP client (rmcp), code mode (rquickjs), lazy LSP, shadow git (ADR 0005, 0007).
//!
//! The core tools carry Claude Code's names and input schemas. Read, Edit, Write and
//! [`ApplyPatch`], which the GPT family uses in place of Edit and Write, share one [`FileState`]
//! per session.

mod apply_patch;
mod bash;
mod edit;
mod files;
mod glob;
mod grep;
mod notebook;
mod read;
mod shell;
mod skill;
mod task;
mod todo;
mod tool_search;
mod walk;
mod webfetch;
mod websearch;
mod write;

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tmrw_provider::{ToolContent, ToolSpec};

pub use apply_patch::ApplyPatch;
pub use bash::Bash;
pub use edit::Edit;
pub use files::FileState;
pub use glob::Glob;
pub use grep::Grep;
pub use notebook::NotebookEdit;
pub use read::Read;
pub use shell::{Shells, TaskStop};
pub use skill::{Skill, SkillDef, load_skills};
pub use task::{
    AgentDef, Background, CALLER, Caller, Finished, MAX_CONCURRENT, MAX_DEPTH, Slot, Started,
    SubagentRun, SubagentRunner, Task, builtin_agents, load_agents, parse_agent,
};
pub use todo::{Todo, TodoList, TodoStatus, TodoWrite};
pub use tool_search::ToolSearch;
pub use webfetch::WebFetch;
pub use websearch::WebSearch;
pub use write::Write;

/// Where this process puts the files it hands to the model to `Read`: the full output of a long
/// command and the output of the background ones. Private to the user (mode 0700 once created).
pub fn scratch_dir() -> PathBuf {
    std::env::temp_dir().join(format!("tmrw-{}", std::process::id()))
}

/// `Ok` is the content of a successful `tool_result`, `Err` the content of one with `is_error`.
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>>;

    /// Whether calls of this tool may run at the same time as other such calls of the same turn:
    /// true for tools that change nothing the others read.
    fn concurrent(&self) -> bool {
        false
    }

    /// The content of the `tool_result`. Text unless the tool answers with blocks, as
    /// [`ToolSearch`] does with `tool_reference`s.
    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, String>> {
        Box::pin(async move { self.call(input).await.map(ToolContent::from) })
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
    /// Tools the model finds with [`ToolSearch`] and calls by name: `specs()` lists them last,
    /// marked `defer_loading`, so that they stay out of the cached prefix.
    deferred: Vec<Arc<dyn Tool>>,
    background: Option<Arc<Background>>,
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
        self.tools.push(Arc::new(tool));
    }

    /// Registers a tool that other registries share too, such as `Task`: one agent list and one
    /// description, so that a subagent with the same tools sends the same tool prefix.
    pub fn register_shared(&mut self, tool: Arc<dyn Tool>) {
        self.tools.push(tool);
    }

    /// Keeps the tools, deferred ones included, for which `keep` returns true, in their order.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.tools.retain(|tool| keep(&tool.spec().name));
        self.deferred.retain(|tool| keep(&tool.spec().name));
    }

    /// The subagents that run in the background for the sessions of this registry; the agent loop
    /// waits for them and hands their results to the model.
    pub fn set_background(&mut self, background: Arc<Background>) {
        self.background = Some(background);
    }

    pub fn background(&self) -> Option<&Arc<Background>> {
        self.background.as_ref()
    }

    /// A tool the request lists with `defer_loading`: the model calls it once [`ToolSearch`] has
    /// returned a reference to it. Call [`Self::enable_tool_search`] once all are registered.
    pub fn register_deferred(&mut self, tool: impl Tool + 'static) {
        self.deferred.push(Arc::new(tool));
    }

    /// Adds [`ToolSearch`] over the deferred tools, unless there are none: then `specs()` stays
    /// what it would be without MCP. Call it after the other tools, as its spec comes last of
    /// the tools that are not deferred. `deferred_tools` is the provider's capability: without
    /// it, the search also describes each tool in text.
    pub fn enable_tool_search(&mut self, deferred_tools: bool) {
        if self.deferred.is_empty() {
            return;
        }
        let names = self.deferred.iter().map(|tool| tool.spec()).collect();
        self.register(ToolSearch::new(names, !deferred_tools));
    }

    /// The tools that are not deferred, then the deferred ones marked `defer_loading`. This order
    /// keeps the cache breakpoint on a tool that can carry it, and the deferred tools, which the
    /// API leaves out of the cached prefix, after it.
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .iter()
            .map(|tool| tool.spec())
            .chain(self.deferred.iter().map(|tool| ToolSpec {
                defer_loading: true,
                ..tool.spec()
            }))
            .collect()
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools
            .iter()
            .chain(&self.deferred)
            .map(|tool| tool.as_ref())
            .find(|tool| tool.spec().name == name)
    }
}

fn parse_input<T: DeserializeOwned>(tool: &str, input: Value) -> Result<T, String> {
    serde_json::from_value(input).map_err(|err| format!("Invalid input for {tool}: {err}"))
}
