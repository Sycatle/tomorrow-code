use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;

use crate::{Tool, parse_input};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub content: String,
    pub status: TodoStatus,
    #[serde(rename = "activeForm")]
    pub active_form: String,
}

/// The todo list of a session. Clones share it, so the host can read what the model wrote.
#[derive(Clone, Default)]
pub struct TodoList(Arc<Mutex<Vec<Todo>>>);

impl TodoList {
    pub fn items(&self) -> Vec<Todo> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

pub struct TodoWrite {
    list: TodoList,
}

impl TodoWrite {
    pub fn new(list: TodoList) -> Self {
        Self { list }
    }
}

#[derive(Deserialize)]
struct Input {
    todos: Vec<Todo>,
}

impl Tool for TodoWrite {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "TodoWrite".into(),
            description: "Creates and updates the task list of the current session, to plan \
                and track multi-step work. Each call replaces the whole list. Use it for tasks \
                with three or more steps; skip it for a single trivial task. Keep exactly one \
                task in_progress at a time, and mark a task completed as soon as it is done. \
                content is the imperative form (\"Run the tests\"), activeForm the present \
                continuous form shown while it runs (\"Running the tests\")."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "description": "The updated todo list",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string", "minLength": 1 },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed"]
                                },
                                "activeForm": { "type": "string", "minLength": 1 }
                            },
                            "required": ["content", "status", "activeForm"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["todos"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("TodoWrite", input)?;
            if let Some(position) = input.todos.iter().position(|todo| {
                todo.content.trim().is_empty() || todo.active_form.trim().is_empty()
            }) {
                return Err(format!(
                    "Invalid input for TodoWrite: todo {} has an empty content or activeForm",
                    position + 1
                ));
            }
            // Like Claude Code, a fully completed list is cleared.
            let done = input
                .todos
                .iter()
                .all(|todo| todo.status == TodoStatus::Completed);
            *self
                .list
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                if done { Vec::new() } else { input.todos };
            Ok(
                "Todos have been modified successfully. Ensure that you continue to use the \
                todo list to track your progress. Please proceed with the current task list \
                if applicable."
                    .into(),
            )
        })
    }
}
