//! `RequestEffort`, tmrw's own tool through which the model asks for more reasoning effort. The
//! tool only checks the request: the core decides (budget of the tree and of the ticket, windows
//! of the account), journals the answer and puts it in the `tool_result` ([`EffortRequest::of`]).
//! It is deferred behind `ToolSearch` and offered only when the Router is on.

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::{Effort, ToolSpec};

use crate::Tool;

/// What the model reads until the core has answered.
const PENDING: &str = "Effort request received.";

/// The tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct RequestEffort;

impl RequestEffort {
    pub const NAME: &str = "RequestEffort";
}

impl Tool for RequestEffort {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: Self::NAME.to_owned(),
            description: "Ask for a higher reasoning effort when the work in front of you needs \
                more thought than the current effort gives it. Say why in `reason`. The answer \
                tells you whether the request is granted; a granted effort applies from your next \
                message. A request is refused when the budget or the usage windows leave no room."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "level": {
                        "type": "string",
                        "enum": ["low", "medium", "high", "xhigh", "max"],
                        "description": "The effort asked for."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Why the work needs it, in one sentence."
                    }
                },
                "required": ["level", "reason"],
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            match EffortRequest::deserialize(&input) {
                Ok(_) => Ok(PENDING.to_owned()),
                Err(error) => Err(format!("InputValidationError: {error}")),
            }
        })
    }
}

/// What the model asked for.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct EffortRequest {
    level: String,
    reason: String,
}

impl EffortRequest {
    /// The request a call of `name` with `input` makes, when it is a `RequestEffort` call whose
    /// input reads as one.
    pub fn of(name: &str, input: &Value) -> Option<Self> {
        (name == RequestEffort::NAME)
            .then(|| Self::deserialize(input).ok())
            .flatten()
    }

    /// The effort asked for; `None` when the level is none of the five.
    pub fn level(&self) -> Option<Effort> {
        self.level.parse().ok()
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }
}
