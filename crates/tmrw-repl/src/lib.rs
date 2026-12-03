//! Code mode engine (#85): one QuickJS context per REPL, kept from one script to the next.
//!
//! The context has no file system, no network and no clock beyond `Date`: a script reaches the
//! outside only through the tools its [`ToolHost`] puts in its globals, each call awaited from
//! Rust, so the time a tool call takes is not counted against the script's own running time.

mod calls;
mod engine;
mod host;
mod output;
mod script;
mod stop;
mod thrown;
mod watch;
mod workflow;

pub use engine::Repl;
pub use host::{CallOutcome, NoTools, ToolHost};
pub use output::{EvalOutput, StoppedBy};
pub use script::Script;
pub use stop::StopSignal;
pub use workflow::{AgentRunner, Workflow, WorkflowMeta};
