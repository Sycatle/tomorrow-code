//! `type: "mcp_tool"`: a tool of an MCP server the session is connected to, called with an input
//! the hook's event fills, its text read as a command's stdout.

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use crate::event::HookEvent;
use crate::handler::{Call, Handler, Launch, Response};

/// What calls the tools of the session's MCP servers for hooks: the host, which holds them. A
/// hook's call skips the permission rules, as in Claude Code.
pub trait McpCaller: Send + Sync {
    /// The text `tool` of `server` answered, or why it could not: not connected, no such tool,
    /// or the error the tool answered.
    fn call(
        &self,
        server: &str,
        tool: &str,
        input: Value,
    ) -> BoxFuture<'static, Result<String, String>>;
}

/// The events whose hooks may fire outside the main conversation's turn: a call there could be
/// read by the server as the main session's.
const DETACHED: [HookEvent; 7] = [
    HookEvent::ConfigChange,
    HookEvent::Elicitation,
    HookEvent::ElicitationResult,
    HookEvent::FileChanged,
    HookEvent::Notification,
    HookEvent::WorktreeCreate,
    HookEvent::WorktreeRemove,
];

#[derive(Debug)]
pub(crate) struct McpToolHook {
    server: String,
    tool: String,
    /// `input`: string values may hold `${path.to.field}` of the event's JSON.
    input: Map<String, Value>,
    /// `server/tool`, what messages call the hook by.
    label: String,
}

impl McpToolHook {
    pub(crate) fn new(server: String, tool: String, input: Map<String, Value>) -> Self {
        let label = format!("{server}/{tool}");
        Self {
            server,
            tool,
            input,
            label,
        }
    }

    /// Why the hook may not call its server on `event`, as Claude Code words it.
    fn refusal(&self, event: Option<HookEvent>, subagent: bool) -> Option<String> {
        let detached = event.is_some_and(|event| DETACHED.contains(&event));
        (subagent || detached).then(|| {
            format!(
                "Hooks can't call MCP server '{}' when a subagent or a background session may \
                 have fired them, because the server would read the call as the main session's. \
                 Point this hook at another server.",
                self.server
            )
        })
    }
}

/// `value` with each `${path}` of its strings replaced by that field of `event`: a string as it
/// is, another value as JSON, nothing when absent.
fn fill(value: &Value, event: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(substitute(text, event)),
        Value::Array(items) => Value::Array(items.iter().map(|item| fill(item, event)).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, item)| (key.clone(), fill(item, event)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn substitute(text: &str, event: &Value) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        let path = &after[..end];
        let valid = path
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && path
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
        out.push_str(&rest[..start]);
        if valid {
            let found = path
                .split('.')
                .try_fold(event, |value, key| value.as_object()?.get(key));
            match found {
                None | Some(Value::Null) => {}
                Some(Value::String(text)) => out.push_str(text),
                Some(other) => out.push_str(&other.to_string()),
            }
        } else {
            out.push_str(&rest[start..start + 3 + end]);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

impl Handler for McpToolHook {
    fn label(&self) -> &str {
        &self.label
    }

    fn key(&self) -> String {
        format!(
            "mcp_tool\0{}\0{}\0{}",
            self.server,
            self.tool,
            Value::Object(self.input.clone())
        )
    }

    fn run<'a>(&'a self, call: Call<'a>, launch: &'a Launch) -> BoxFuture<'a, Response> {
        Box::pin(async move {
            let event = serde_json::from_str::<Value>(call.input).unwrap_or_default();
            let name = event["hook_event_name"].as_str().unwrap_or_default();
            let subagent = call.subagent || event.get("agent_id").is_some();
            if let Some(refusal) = self.refusal(HookEvent::parse(name), subagent) {
                tracing::warn!("Hooks: mcp_tool hook refused \u{2014} {refusal}");
                return Response::Failed(refusal);
            }
            let Some(caller) = &launch.mcp else {
                return Response::Failed(format!(
                    "mcp_tool hooks are not available for the '{name}' hook event (no MCP client \
                     context)"
                ));
            };
            let input = fill(&Value::Object(self.input.clone()), &event);
            match caller.call(&self.server, &self.tool, input).await {
                Ok(stdout) => Response::Exited {
                    code: Some(0),
                    stdout,
                    stderr: String::new(),
                },
                Err(error) if error.is_empty() => {
                    Response::Failed("MCP tool returned an error".into())
                }
                Err(error) => Response::Failed(error),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_input_is_filled_from_the_event() {
        let event = json!({"tool_input": {"file_path": "/a.rs", "n": 3}, "cwd": "/p"});
        let input = json!({
            "path": "${tool_input.file_path}",
            "all": "${tool_input}",
            "missing": "x${nope.deep}y",
            "list": ["${cwd}", 1],
            "odd": "${1bad}"
        });
        assert_eq!(
            fill(&input, &event),
            json!({
                "path": "/a.rs",
                "all": "{\"file_path\":\"/a.rs\",\"n\":3}",
                "missing": "xy",
                "list": ["/p", 1],
                "odd": "${1bad}"
            })
        );
    }

    #[test]
    fn subagents_and_detached_events_are_refused() {
        let hook = McpToolHook::new("s".into(), "t".into(), Map::new());
        assert!(hook.refusal(Some(HookEvent::PreToolUse), false).is_none());
        assert!(hook.refusal(Some(HookEvent::PreToolUse), true).is_some());
        assert!(hook.refusal(Some(HookEvent::Notification), false).is_some());
    }
}
