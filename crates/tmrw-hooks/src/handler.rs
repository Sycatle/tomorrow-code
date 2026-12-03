//! What runs when a hook fires: the handler of one hook entry, whatever its `type`.

use std::fmt::Debug;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;

use crate::event::HookEvent;
use crate::judge::Judge;
use crate::mcp::McpCaller;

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

/// Where a handler runs: the working directory, what its environment adds to tmrw's, and what
/// the settings allow the HTTP hooks and give the model hooks.
#[derive(Clone)]
pub(crate) struct Launch {
    pub(crate) cwd: PathBuf,
    pub(crate) env: Vec<(String, String)>,
    /// `allowedHttpHookUrls`: when set, an HTTP hook runs only towards a URL it matches.
    pub(crate) http_urls: Option<Vec<String>>,
    /// `httpHookAllowedEnvVars`: when set, the only variables an HTTP hook's headers may read.
    pub(crate) http_env: Option<Vec<String>>,
    /// What evaluates the `prompt` and `agent` hooks; without it they fail.
    pub(crate) judge: Option<Arc<dyn Judge>>,
    /// What calls the MCP tools of the `mcp_tool` hooks; without it they fail.
    pub(crate) mcp: Option<Arc<dyn McpCaller>>,
    /// The sandbox's network gate: an HTTP hook connects only where it allows.
    pub(crate) network: Option<Arc<dyn tmrw_sandbox::Gate>>,
}

/// What a hook runs on: the event's JSON, and the conversation so far for the model hooks of
/// `Stop` and `SubagentStop`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Call<'a> {
    pub(crate) input: &'a str,
    pub(crate) transcript: Option<&'a str>,
    /// The event happens in a subagent, not in the main conversation.
    pub(crate) subagent: bool,
    /// Told what the hook has printed so far (stdout, stderr) while it runs.
    pub(crate) progress: Option<Progress<'a>>,
}

/// Where a running hook reports its output so far.
#[derive(Clone, Copy)]
pub(crate) struct Progress<'a>(pub(crate) &'a (dyn Fn(&str, &str) + Send + Sync));

impl Debug for Progress<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Progress")
    }
}

/// One hook entry, ready to run. Each `type` of Claude Code (and of the fork) implements it.
pub(crate) trait Handler: Send + Sync + Debug {
    /// What messages call the hook by: its command, its URL...
    fn label(&self) -> &str;

    /// What tells two copies of one handler apart: a handler defined the same way in two
    /// settings files runs once.
    fn key(&self) -> String;

    /// Runs the hook on `call`, the JSON of the event. The caller bounds it with the timeout of
    /// the hook; dropping the future cancels what it started.
    fn run<'a>(&'a self, call: Call<'a>, launch: &'a Launch) -> BoxFuture<'a, Response>;

    /// Whether the hook runs on `event` with what `launch` allows; one that does not is skipped,
    /// as Claude Code skips it.
    fn runs(&self, _event: HookEvent, _launch: &Launch) -> bool {
        true
    }

    /// Whether the hook judges the conversation itself, which [`Call::transcript`] gives it.
    fn reads_transcript(&self) -> bool {
        false
    }

    /// The `timeout` of the hook on `event` when it sets none.
    fn default_timeout(&self, event: HookEvent) -> Duration {
        event.default_timeout()
    }
}
