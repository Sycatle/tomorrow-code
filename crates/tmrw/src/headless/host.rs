//! The SDK client that drives a `stream-json` run: its `control_request` lines, answered with a
//! `control_response` as Claude Code answers them, while a turn runs or between two.

use std::io::{self, Write};

use clap::ValueEnum;
use serde_json::{Value, json};
use tmrw_core::Command;
use tmrw_provider::Effort;
use tokio::sync::mpsc;

use super::emit;
use super::input::{self, Prompts};
use super::output;
use crate::cli::PermissionMode;
use crate::session::Harness;

/// What the run does once a request is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Continue,
    /// `end_session`: the turn is interrupted and the run ends.
    End,
}

/// What the SDK client changes in the session, and what it asked to take effect at the next turn.
pub struct Host<'a> {
    harness: &'a Harness,
    session_id: String,
    /// The effort the session started with: `max_thinking_tokens: null` goes back to it.
    effort: Option<Effort>,
    /// `set_model`: the model of the next turn.
    model: Option<String>,
}

impl<'a> Host<'a> {
    pub fn new(harness: &'a Harness, session_id: &str, effort: Option<Effort>) -> Self {
        Self {
            harness,
            session_id: session_id.to_owned(),
            effort,
            model: None,
        }
    }

    /// The model `set_model` chose for the next turn, once.
    pub fn take_model(&mut self) -> Option<String> {
        self.model.take()
    }

    /// Answers the `control_request` line `line` on `out`, while a turn runs when `running`.
    /// `commands` reach the core of the session; `prompts` hold the messages that wait for their
    /// turn.
    pub async fn answer(
        &mut self,
        line: &Value,
        running: bool,
        commands: &mpsc::Sender<Command>,
        prompts: &mut Prompts,
        out: &mut impl Write,
    ) -> io::Result<Reply> {
        let request = &line["request"];
        let subtype = request["subtype"].as_str().unwrap_or("none");
        let mut reply = Reply::Continue;
        let answer = match subtype {
            "initialize" => return input::initialize(line, out).map(|()| Reply::Continue),
            // Between two turns there is nothing to interrupt.
            "interrupt" => {
                if running {
                    let _ = commands.send(Command::Interrupt).await;
                }
                Ok(None)
            }
            "end_session" => {
                if running {
                    let _ = commands.send(Command::Interrupt).await;
                }
                reply = Reply::End;
                Ok(None)
            }
            "set_permission_mode" => self.permission_mode(request, out)?,
            "set_model" => self.set_model(request),
            "set_max_thinking_tokens" => self.thinking(request, commands).await,
            "stop_task" => match request["task_id"].as_str() {
                Some(id) => self.harness.stop_task(id).map(|_| None),
                None => Err("stop_task: task_id must be a string".into()),
            },
            "cancel_async_message" => {
                let uuid = request["message_uuid"].as_str().unwrap_or_default();
                let cancelled = prompts.cancel(uuid);
                if cancelled {
                    let line = output::command_lifecycle(&self.session_id, uuid, "cancelled");
                    emit(out, &line)?;
                }
                Ok(Some(match cancelled {
                    true => json!({ "cancelled": true, "message_uuid": uuid }),
                    false => json!({ "cancelled": false }),
                }))
            }
            other => Err(format!("Unsupported control request subtype: {other}")),
        };
        input::respond(out, &line["request_id"], answer)?;
        Ok(reply)
    }

    /// `set_permission_mode`: the mode of the session from its next call on, told by a
    /// `system/status` line.
    fn permission_mode(
        &self,
        request: &Value,
        out: &mut impl Write,
    ) -> io::Result<Result<Option<Value>, String>> {
        let modes = PermissionMode::value_variants()
            .iter()
            .map(|mode| mode.name())
            .collect::<Vec<_>>();
        let Some(mode) = request["mode"]
            .as_str()
            .and_then(|name| PermissionMode::from_str(name, false).ok())
        else {
            return Ok(Err(format!(
                "Cannot set permission mode: must be one of {}",
                modes.join(", ")
            )));
        };
        if let Err(error) = self.harness.permissions().choose(mode) {
            return Ok(Err(error));
        }
        let status = json!({ "permissionMode": mode.name() });
        emit(out, &output::status(&self.session_id, None, status))?;
        Ok(Ok(Some(json!({ "mode": mode.name() }))))
    }

    /// `set_model`: the model that answers from the next turn on.
    fn set_model(&mut self, request: &Value) -> Result<Option<Value>, String> {
        let Some(model) = request["model"].as_str().filter(|model| !model.is_empty()) else {
            return Err("set_model: model must be a string".into());
        };
        self.model = Some(model.to_owned());
        Ok(Some(json!({ "model": model })))
    }

    /// `set_max_thinking_tokens`: tmrw sets an effort, not a budget. The budget picks the nearest
    /// effort; `null` goes back to the effort the session started with.
    async fn thinking(
        &self,
        request: &Value,
        commands: &mpsc::Sender<Command>,
    ) -> Result<Option<Value>, String> {
        let effort = match &request["max_thinking_tokens"] {
            Value::Null => self.effort,
            Value::Number(tokens) => Some(match tokens.as_u64().unwrap_or_default() {
                0..=4_096 => Effort::Low,
                4_097..=16_384 => Effort::Medium,
                16_385..=32_768 => Effort::High,
                _ => Effort::Max,
            }),
            _ => return Err("max_thinking_tokens must be an integer or null".into()),
        };
        if let Some(effort) = effort {
            let _ = commands.send(Command::Effort { effort }).await;
        }
        Ok(None)
    }
}
