//! `--permission-prompt-tool`: an MCP tool, or the SDK client with `stdio`, answers the calls that
//! would ask, in place of a person, with Claude Code's contract. The tool is called with
//! `{tool_name, input, tool_use_id}`; the client gets a `control_request` of subtype
//! `can_use_tool` that adds `permission_suggestions`, `decision_reason` and, for a subagent's call,
//! `agent_id`. Both answer `{"behavior": "allow", "updatedInput": {...}, "updatedPermissions":
//! [...]}` or `{"behavior": "deny", "message": "..."}`.

use std::sync::Arc;

use serde_json::{Value, json};
use tmrw_hooks::PermissionUpdate;
use tmrw_tools::{CALLER, Tool};

use super::hooks::permission_suggestion;
use crate::headless::Asking;

/// The `--permission-prompt-tool` that hands the questions to the SDK client.
pub const STDIO: &str = "stdio";

/// Who answers the permission questions of a headless run.
#[derive(Clone)]
pub struct PromptTool {
    name: String,
    asker: Asker,
}

#[derive(Clone)]
enum Asker {
    Mcp(Arc<dyn Tool>),
    Stdio(Asking),
}

impl std::fmt::Debug for PromptTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PromptTool").field(&self.name).finish()
    }
}

/// A call the prompt tool allowed: the input it runs with, and the permissions to update.
#[derive(Debug, PartialEq)]
pub struct Granted {
    pub input: Value,
    pub updates: Vec<PermissionUpdate>,
}

impl PromptTool {
    pub fn new(tool: Arc<dyn Tool>) -> Self {
        Self {
            name: tool.spec().name,
            asker: Asker::Mcp(tool),
        }
    }

    pub fn stdio(asking: Asking) -> Self {
        Self {
            name: STDIO.to_owned(),
            asker: Asker::Stdio(asking),
        }
    }

    /// Puts the call of `tool` with `input` to the prompt tool; `suggestion` is the allow rule a
    /// person would be offered, `reason` why the call asks.
    ///
    /// # Errors
    /// The text of the refusing `tool_result`: the message of a `deny`, or why the answer could
    /// not be had or read, which refuses too.
    pub async fn ask(
        &self,
        tool: &str,
        input: Value,
        suggestion: Option<&str>,
        reason: &str,
    ) -> Result<Granted, String> {
        let caller = CALLER.try_with(Clone::clone).unwrap_or_default();
        let call = caller.call.to_string();
        let answer = match &self.asker {
            Asker::Mcp(mcp) => {
                let question = json!({ "tool_name": tool, "input": input, "tool_use_id": call });
                let text = mcp.call(question).await.map_err(|error| {
                    format!("Permission prompt tool {} failed: {error}", self.name)
                })?;
                serde_json::from_str::<Value>(&text).map_err(|error| {
                    format!(
                        "Permission prompt tool {} gave an answer that is neither an allow nor \
                         a deny ({error}): {text}",
                        self.name
                    )
                })?
            }
            Asker::Stdio(asking) => {
                let mut request = json!({
                    "subtype": "can_use_tool",
                    "tool_name": tool,
                    "input": input,
                    "permission_suggestions": suggestion.map(permission_suggestion).into_iter().collect::<Vec<_>>(),
                    "decision_reason": reason,
                    "tool_use_id": call,
                });
                if caller.depth > 0 {
                    request["agent_id"] = caller.session.to_string().into();
                }
                asking.ask(request).await.map_err(|error| {
                    format!("Permission prompt tool {} failed: {error}", self.name)
                })?
            }
        };
        match answer["behavior"].as_str() {
            Some("allow") => Ok(Granted {
                input: answer
                    .get("updatedInput")
                    .filter(|updated| updated.is_object())
                    .cloned()
                    .unwrap_or(input),
                updates: answer["updatedPermissions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(PermissionUpdate::parse)
                    .collect(),
            }),
            Some("deny") => match answer["message"].as_str().unwrap_or_default().trim() {
                "" => Err(format!(
                    "Permission to use {tool} was denied by {}",
                    self.name
                )),
                message => Err(message.to_owned()),
            },
            _ => Err(format!(
                "Permission prompt tool {} gave an answer that is neither an allow nor a deny: \
                 {answer}",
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
            .scope(
                caller,
                prompt.ask("Bash", json!({ "command": "ls" }), None, ""),
            )
            .await
            .map(|granted| granted.input);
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
            allow.ask("Read", json!({ "a": 1 }), None, "").await,
            Ok(Granted {
                input: json!({ "a": 1 }),
                updates: Vec::new()
            })
        );
        let (deny, _) = prompt(json!({ "behavior": "deny", "message": "not today" }));
        assert_eq!(
            deny.ask("Bash", json!({}), None, "").await,
            Err("not today".into())
        );
        let (garbled, _) = prompt(json!({ "behavior": "maybe" }));
        assert!(garbled.ask("Bash", json!({}), None, "").await.is_err());
    }
}
