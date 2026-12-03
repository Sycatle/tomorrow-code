use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_provider::{ADVISOR_TOOL, ToolSpec};

use crate::Tool;

/// The API's own `advisor` tool: a stronger model that reads the conversation and gives advice,
/// run on the server (beta `advisor-tool-2026-03-01`), which answers with `server_tool_use` and
/// `advisor_tool_result` blocks, or `advisor_tool_unavailable`, so `call` is never reached.
pub struct Advisor {
    model: String,
}

impl Advisor {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
        }
    }
}

impl Tool for Advisor {
    fn spec(&self) -> ToolSpec {
        ToolSpec::server(
            "Advisor",
            json!({ "type": ADVISOR_TOOL, "name": "advisor", "model": self.model }),
        )
    }

    fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async {
            Err(
                "Advisor runs on the API side: its advice arrives in the model's own turn, \
                 it is not a tool to call."
                    .into(),
            )
        })
    }
}
