//! What runs when a hook fires: the handler of one hook entry, whatever its `type`.

use std::fmt::Debug;
use std::path::PathBuf;

use futures::future::BoxFuture;

/// How a handler's run ended, before the protocol reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Response {
    /// The hook ran to its end: an exit code (`None` when a signal killed it) and what it printed.
    /// An HTTP hook that answered 2xx, or an MCP tool that answered, ends this way with code 0
    /// and its body on stdout.
    Exited {
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    /// The hook did not run, or failed outside the exit code protocol: a command that cannot
    /// start, an HTTP error, an MCP tool that answered an error.
    Failed(String),
    /// The hook reached its `timeout` and was cancelled; what it printed is discarded.
    TimedOut,
}

/// Where a handler runs: the working directory and what its environment adds to tmrw's.
#[derive(Debug, Clone)]
pub(crate) struct Launch {
    pub(crate) cwd: PathBuf,
    pub(crate) env: Vec<(String, String)>,
}

/// One hook entry, ready to run. Each `type` of Claude Code (and of the fork) implements it.
pub(crate) trait Handler: Send + Sync + Debug {
    /// What messages call the hook by: its command, its URL...
    fn label(&self) -> &str;

    /// What tells two copies of one handler apart: a handler defined the same way in two
    /// settings files runs once.
    fn key(&self) -> String;

    /// Runs the hook on `input`, the JSON of the event. The caller bounds it with the timeout of
    /// the hook; dropping the future cancels what it started.
    fn run<'a>(&'a self, input: &'a str, launch: &'a Launch) -> BoxFuture<'a, Response>;
}
