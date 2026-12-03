use futures::future::BoxFuture;
use serde_json::Value;

/// What a tool call made by a script came to.
#[derive(Debug, Clone)]
pub enum CallOutcome {
    /// The tool's result, which the script's `await` returns.
    Returned(Value),
    /// The tool failed: the script's `await` throws an `Error` with this message.
    Failed(String),
    /// The person said No at the call's permission prompt: the script stops.
    Declined,
}

/// The tools a script can call: each name becomes an async global (`await Read({file_path})`),
/// and each call comes here, one by one, in the order the script makes them.
pub trait ToolHost: Sync {
    fn globals(&self) -> Vec<String>;

    fn call(&self, name: String, input: Value) -> BoxFuture<'_, CallOutcome>;
}

/// A REPL with no tools: plain JavaScript only.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTools;

impl ToolHost for NoTools {
    fn globals(&self) -> Vec<String> {
        Vec::new()
    }

    fn call(&self, name: String, _input: Value) -> BoxFuture<'_, CallOutcome> {
        Box::pin(async move { CallOutcome::Failed(format!("No such tool available: {name}")) })
    }
}
