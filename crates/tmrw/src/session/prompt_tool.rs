//! `--permission-prompt-tool`: an MCP tool answers the calls that would ask, in place of a person,
//! with Claude Code's contract. It is called with `{tool_name, input, tool_use_id}` and answers
//! with a text holding `{"behavior": "allow", "updatedInput": {...}}` or
//! `{"behavior": "deny", "message": "..."}`.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_tools::{CALLER, Tool};

/// The MCP tool that answers the permission questions of a headless run.
#[derive(Clone)]
pub struct PromptTool {
    name: String,
    tool: Arc<dyn Tool>,
}

impl std::fmt::Debug for PromptTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PromptTool").field(&self.name).finish()
    }
}

/// What the tool answers, in Claude Code's shape.
#[derive(Deserialize)]
#[serde(tag = "behavior", rename_all = "lowercase")]
enum Verdict {
    Allow {
        #[serde(rename = "updatedInput")]
        updated_input: Option<Value>,
    },
    Deny {
        #[serde(default)]
        message: String,
    },
}

impl PromptTool {
    pub fn new(tool: Arc<dyn Tool>) -> Self {
        Self {
            name: tool.spec().name,
            tool,
        }
    }

    /// Puts the call of `tool` with `input` to the MCP tool.
    ///
    /// # Errors
    /// The text of the refusing `tool_result`: the message of a `deny`, or why the answer could
    /// not be had or read, which refuses too.
    pub async fn ask(&self, tool: &str, input: Value) -> Result<Value, String> {
        let call = CALLER
            .try_with(|caller| caller.call.to_string())
            .unwrap_or_default();
        let question = json!({ "tool_name": tool, "input": input, "tool_use_id": call });
        let answer = self
            .tool
            .call(question)
            .await
            .map_err(|error| format!("Permission prompt tool {} failed: {error}", self.name))?;
        match serde_json::from_str::<Verdict>(&answer) {
            Ok(Verdict::Allow { updated_input }) => Ok(updated_input.unwrap_or(input)),
            Ok(Verdict::Deny { message }) if message.trim().is_empty() => Err(format!(
                "Permission to use {tool} was denied by {}",
                self.name
            )),
            Ok(Verdict::Deny { message }) => Err(message),
            Err(error) => Err(format!(
                "Permission prompt tool {} gave an answer that is neither an allow nor a deny \
                 ({error}): {answer}",
                self.name
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::future::BoxFuture;
    use tmrw_provider::ToolSpec;
    use tmrw_tools::Caller;

    use super::*;

    /// Answers with `reply` and keeps the question.
    struct Answering {
        reply: String,
        asked: std::sync::Mutex<Vec<Value>>,
    }

    impl Tool for Answering {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "mcp__perm__approve".into(),
                description: String::new(),
                input_schema: json!({ "type": "object" }),
                defer_loading: false,
            }
        }

        fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
            self.asked.lock().unwrap().push(input);
            let reply = self.reply.clone();
            Box::pin(async move { Ok(reply) })
        }
    }

    fn prompt(reply: Value) -> (PromptTool, Arc<Answering>) {
        let tool = Arc::new(Answering {
            reply: reply.to_string(),
            asked: std::sync::Mutex::default(),
        });
        (PromptTool::new(tool.clone()), tool)
    }

    #[tokio::test]
    async fn the_tool_is_asked_with_the_call_and_may_change_its_input() {
        let (prompt, tool) = prompt(json!({
            "behavior": "allow",
            "updatedInput": { "command": "ls -a" },
        }));
        let caller = Caller {
            call: "toolu_1".into(),
            ..Caller::default()
        };
        let input = CALLER
            .scope(caller, prompt.ask("Bash", json!({ "command": "ls" })))
            .await;
        assert_eq!(input, Ok(json!({ "command": "ls -a" })));
        assert_eq!(
            tool.asked.lock().unwrap()[0],
            json!({ "tool_name": "Bash", "input": { "command": "ls" }, "tool_use_id": "toolu_1" })
        );
    }

    #[tokio::test]
    async fn an_allow_without_input_keeps_it_and_a_deny_gives_its_message() {
        let (allow, _) = prompt(json!({ "behavior": "allow" }));
        assert_eq!(
            allow.ask("Read", json!({ "a": 1 })).await,
            Ok(json!({ "a": 1 }))
        );
        let (deny, _) = prompt(json!({ "behavior": "deny", "message": "not today" }));
        assert_eq!(deny.ask("Bash", json!({})).await, Err("not today".into()));
        let (garbled, _) = prompt(json!({ "behavior": "maybe" }));
        assert!(garbled.ask("Bash", json!({})).await.is_err());
    }
}
