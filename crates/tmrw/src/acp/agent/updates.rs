//! The events of the core, told as the `session/update` notifications of ACP.

use std::collections::HashSet;

use serde_json::{Value, json};
use tmrw_core::Event;
use tmrw_provider::{ContentBlock, Message, Role, StopReason};

/// Translates the events of one session; remembers the calls that were told as a plan.
#[derive(Default)]
pub struct Updates {
    plans: HashSet<String>,
}

impl Updates {
    /// The `update` objects the event gives, in order.
    pub fn of(&mut self, event: &Event) -> Vec<Value> {
        match event {
            Event::TextDelta { text, .. } => vec![chunk("agent_message_chunk", text)],
            Event::ThinkingDelta { text, .. } => vec![chunk("agent_thought_chunk", text)],
            Event::ToolCall {
                id, name, input, ..
            } => self.call(id, name, input),
            Event::ToolResult {
                id,
                content,
                is_error,
                ..
            } if !self.plans.remove(id) => vec![result(id, &content.text(), *is_error)],
            _ => Vec::new(),
        }
    }

    /// The updates that tell a message of the past of a session the client loads, in order.
    pub fn replayed(&mut self, message: &Message) -> Vec<Value> {
        let mut updates = Vec::new();
        for block in &message.content {
            match (message.role, block) {
                (Role::User, ContentBlock::Text { text, .. }) => {
                    updates.push(chunk("user_message_chunk", text));
                }
                (Role::Assistant, ContentBlock::Text { text, .. }) => {
                    updates.push(chunk("agent_message_chunk", text));
                }
                (Role::Assistant, ContentBlock::Thinking { thinking, .. }) => {
                    updates.push(chunk("agent_thought_chunk", thinking));
                }
                (_, ContentBlock::ToolUse { id, name, input }) => {
                    updates.extend(self.call(id, name, input));
                }
                (
                    _,
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    },
                ) if !self.plans.remove(tool_use_id) => {
                    updates.push(result(tool_use_id, &content.text(), *is_error));
                }
                _ => {}
            }
        }
        updates
    }

    fn call(&mut self, id: &str, name: &str, input: &Value) -> Vec<Value> {
        let path = path_of(input);
        let locations: Vec<Value> = path
            .map(|path| json!({ "path": path }))
            .into_iter()
            .collect();
        let mut call = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": title(name, input, path),
            "kind": kind(name),
            "status": "in_progress",
            "rawInput": input,
            "locations": locations,
        });
        let diffs = diffs(name, input, path);
        if !diffs.is_empty() {
            call["content"] = Value::Array(diffs);
        }
        let mut updates = vec![call];
        if let Some(plan) = plan(name, input) {
            self.plans.insert(id.to_owned());
            updates.push(plan);
        }
        updates
    }
}

/// The `stopReason` of ACP for the end of a turn.
pub fn stop_reason(reason: &StopReason) -> &'static str {
    match reason {
        StopReason::MaxTokens => "max_tokens",
        StopReason::Refusal => "refusal",
        _ => "end_turn",
    }
}

fn result(id: &str, text: &str, is_error: bool) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": id,
        "status": if is_error { "failed" } else { "completed" },
        "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
    })
}

fn chunk(kind: &str, text: &str) -> Value {
    json!({
        "sessionUpdate": kind,
        "content": { "type": "text", "text": text },
    })
}

fn kind(tool: &str) -> &'static str {
    match tool {
        "Read" | "NotebookRead" => "read",
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => "edit",
        "Bash" | "BashOutput" => "execute",
        "Grep" | "Glob" | "LS" => "search",
        "WebFetch" | "WebSearch" => "fetch",
        "Task" | "Agent" | "TodoWrite" | "ExitPlanMode" => "think",
        _ => "other",
    }
}

fn title(tool: &str, input: &Value, path: Option<&str>) -> String {
    let detail = match tool {
        "Bash" => input["command"].as_str(),
        "Grep" | "Glob" => input["pattern"].as_str(),
        "WebFetch" => input["url"].as_str(),
        "WebSearch" => input["query"].as_str(),
        "Task" | "Agent" => input["description"].as_str(),
        _ => path,
    };
    match detail {
        Some(detail) => format!("{tool} {detail}"),
        None => tool.to_owned(),
    }
}

/// The edits of a call as `diff` contents: the old text is absent for a new file.
fn diffs(tool: &str, input: &Value, path: Option<&str>) -> Vec<Value> {
    let Some(path) = path else {
        return Vec::new();
    };
    let diff = |old: Option<&Value>, new: &Value| {
        json!({
            "type": "diff",
            "path": path,
            "oldText": old.cloned().unwrap_or(Value::Null),
            "newText": new,
        })
    };
    match tool {
        "Write" => vec![diff(None, &input["content"])],
        "Edit" => vec![diff(Some(&input["old_string"]), &input["new_string"])],
        "MultiEdit" => input["edits"]
            .as_array()
            .map(|edits| {
                edits
                    .iter()
                    .map(|edit| diff(Some(&edit["old_string"]), &edit["new_string"]))
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// The plan of a `TodoWrite` call.
fn plan(tool: &str, input: &Value) -> Option<Value> {
    if tool != "TodoWrite" {
        return None;
    }
    let entries: Vec<Value> = input["todos"]
        .as_array()?
        .iter()
        .map(|todo| {
            json!({
                "content": todo["content"].as_str().unwrap_or_default(),
                "priority": "medium",
                "status": match todo["status"].as_str() {
                    Some("in_progress") => "in_progress",
                    Some("completed") => "completed",
                    _ => "pending",
                },
            })
        })
        .collect();
    Some(json!({ "sessionUpdate": "plan", "entries": entries }))
}

/// Whether the tool edits a file the client may hold open.
pub fn edits(tool: &str) -> bool {
    kind(tool) == "edit"
}

/// The file a call names.
pub fn path_of(input: &Value) -> Option<&str> {
    ["file_path", "path", "notebook_path"]
        .iter()
        .find_map(|key| input[key].as_str())
}
