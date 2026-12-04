//! The SDK client that drives a `stream-json` run: its `control_request` lines, answered with a
//! `control_response` as Claude Code answers them, while a turn runs or between two.

use std::collections::VecDeque;
use std::io::{self, Write};

use clap::ValueEnum;
use serde_json::{Value, json};
use tmrw_core::{Command, ContextReport};
use tmrw_policy::Source;
use tmrw_provider::Effort;
use tmrw_tools::Expansion;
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
    /// The account the run started on and the model it started with, for `initialize`.
    account: Option<String>,
    model_now: String,
    /// `set_model`: the model of the next turn.
    model: Option<String>,
    /// The `get_context_usage` requests waiting for the core's answer, by `request_id`.
    context: VecDeque<Value>,
    /// The `rewind_files` requests waiting for the core's answer, by `request_id`.
    rewinds: VecDeque<Value>,
    /// The messages the client sent with a `uuid`, with the time (ms since the epoch) they were sent.
    sent: Vec<(String, i64)>,
    /// `apply_flag_settings`: the settings the client laid over the flag level, merged.
    flags: Value,
}

impl<'a> Host<'a> {
    pub fn new(harness: &'a Harness, info: &crate::session::SessionInfo) -> Self {
        Self {
            harness,
            session_id: info.id.clone(),
            effort: info.effort,
            account: info.account.clone(),
            model_now: info.model.clone(),
            model: None,
            context: VecDeque::new(),
            rewinds: VecDeque::new(),
            sent: Vec::new(),
            flags: Value::Object(serde_json::Map::new()),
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
            "initialize" => {
                let models = self.harness.host().models();
                let told = input::Told {
                    style: self.harness.style_told(),
                    account: self.account.as_deref(),
                    model: &self.model_now,
                    models: &models,
                };
                return input::initialize(line, told, out).map(|()| Reply::Continue);
            }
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
            "mcp_status" => Ok(Some(json!({ "mcpServers": self.harness.mcp_servers() }))),
            "mcp_set_servers" => match request["servers"].as_object() {
                Some(servers) => {
                    let done = self.harness.mcp_control().set_managed(servers);
                    Ok(Some(json!({
                        "added": done.added,
                        "removed": done.removed,
                        "errors": done.errors,
                    })))
                }
                None => Err("mcp_set_servers: servers must be an object".into()),
            },
            "mcp_reconnect" => self.reconnect(request).await,
            "mcp_toggle" => self.toggle(request).await,
            "get_settings" => Ok(Some(self.settings())),
            "apply_flag_settings" => self.apply_flags(request).map(|_| None),
            // tmrw keeps no read-state cache to seed: the files are read again when edited.
            "seed_read_state" => match request["path"].is_string() {
                true => Ok(None),
                false => Err("seed_read_state: path must be a string".into()),
            },
            "reload_plugins" => Ok(Some(self.reload_plugins().await)),
            // Answered once the core tells how the context divides.
            "get_context_usage" => {
                if commands.send(Command::Context).await.is_ok() {
                    self.context.push_back(line["request_id"].clone());
                    return Ok(reply);
                }
                Err("the session has ended".into())
            }
            "rewind_files" => match self.rewind(line, commands).await {
                Ok(None) => return Ok(reply),
                other => other,
            },
            other => Err(format!("Unsupported control request subtype: {other}")),
        };
        input::respond(out, &line["request_id"], answer)?;
        Ok(reply)
    }

    /// Whether a `get_context_usage` or a `rewind_files` waits for the core's answer.
    pub fn awaits_context(&self) -> bool {
        !self.context.is_empty() || !self.rewinds.is_empty()
    }

    /// Notes a message sent with its `uuid`, for `rewind_files` to find the time it was sent.
    pub fn sent(&mut self, uuid: &str) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64);
        self.sent.push((uuid.to_owned(), now));
    }

    /// `rewind_files`: puts the files back as they were before the message `user_message_id`;
    /// a `dry_run` only says it can. `None` while the core does it.
    async fn rewind(
        &mut self,
        line: &Value,
        commands: &mpsc::Sender<Command>,
    ) -> Result<Option<Value>, String> {
        let request = &line["request"];
        let Some(uuid) = request["user_message_id"].as_str() else {
            return Err("rewind_files: user_message_id must be a string".into());
        };
        let refuse = |error: String| Ok(Some(json!({ "canRewind": false, "error": error })));
        let Some((_, since)) = self.sent.iter().find(|(id, _)| id == uuid) else {
            return refuse(format!("No message found with ID: {uuid}"));
        };
        if !self.harness.checkpointing() {
            return refuse("File checkpointing is not enabled".to_owned());
        }
        if request["dry_run"].as_bool() == Some(true) {
            return Ok(Some(json!({ "canRewind": true })));
        }
        let rewind = Command::Rewind {
            back: 1,
            conversation: false,
            code_since: Some(*since),
        };
        commands
            .send(rewind)
            .await
            .map_err(|_| "the session has ended".to_owned())?;
        self.rewinds.push_back(line["request_id"].clone());
        Ok(None)
    }

    /// Answers the oldest `rewind_files` with what the core did to the files.
    pub fn rewound(
        &mut self,
        code: Option<&Result<tmrw_core::Undo, tmrw_core::SnapshotError>>,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let Some(request_id) = self.rewinds.pop_front() else {
            return Ok(());
        };
        let answer = match code {
            Some(Ok(tmrw_core::Undo::Restored { paths })) => {
                json!({ "canRewind": true, "filesChanged": paths })
            }
            Some(Ok(tmrw_core::Undo::Nothing)) | None => {
                json!({ "canRewind": true, "filesChanged": [] })
            }
            Some(Err(_)) => {
                json!({ "canRewind": false, "error": "The files could not be put back" })
            }
        };
        input::respond(out, &request_id, Ok(Some(answer)))
    }

    /// Answers the oldest `get_context_usage` with `report`, as Claude Code counts the context:
    /// by category, against the window of `model`.
    pub fn context(
        &mut self,
        report: &ContextReport,
        model: &str,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let Some(request_id) = self.context.pop_front() else {
            return Ok(());
        };
        let parts = &report.parts;
        let total = report.measured.unwrap_or_else(|| parts.total());
        let percentage = match report.window {
            0 => 0.0,
            window => (total as f64 * 100.0 / window as f64).round(),
        };
        let categories = [
            ("System prompt", parts.system),
            ("Memory files", parts.instructions),
            ("System tools", parts.tools),
            ("Messages", parts.history),
            ("Tool results", parts.tool_outputs),
        ]
        .map(|(name, tokens)| json!({ "name": name, "tokens": tokens }));
        let usage = json!({
            "categories": categories,
            "totalTokens": total,
            "maxTokens": report.window,
            "rawMaxTokens": report.window,
            "percentage": percentage,
            "model": model,
        });
        input::respond(out, &request_id, Ok(Some(usage)))
    }

    /// `mcp_reconnect`: closes the server's connection and opens it again.
    async fn reconnect(&self, request: &Value) -> Result<Option<Value>, String> {
        let name = server_name(request)?;
        match self.harness.mcp_control().reconnect(name).await {
            Some(_) => Ok(None),
            None => Err(format!("Server not found: {name}")),
        }
    }

    /// `reload_plugins`: the plugins, skills and commands read again (`/reload-plugins --force`),
    /// told with what the session offers once they are.
    async fn reload_plugins(&self) -> Value {
        let report = match self
            .harness
            .expand("/reload-plugins --force", &self.session_id)
            .await
        {
            Expansion::Local(text) => text,
            _ => String::new(),
        };
        json!({ "message": report, "mcpServers": self.harness.mcp_servers() })
    }

    /// `mcp_toggle`: enables or disables the server, for this session and the next ones.
    async fn toggle(&self, request: &Value) -> Result<Option<Value>, String> {
        let name = server_name(request)?;
        let Some(enabled) = request["enabled"].as_bool() else {
            return Err("mcp_toggle: enabled must be a boolean".into());
        };
        let control = self.harness.mcp_control();
        let found = match enabled {
            true => control.enable(name).await?.is_some(),
            false => control.disable(name)?,
        };
        match found {
            true => Ok(None),
            false => Err(format!("Server not found: {name}")),
        }
    }

    /// `apply_flag_settings`: lays `settings` over the flag level; a `model` takes effect from
    /// the next turn, `null` removing the key.
    fn apply_flags(&mut self, request: &Value) -> Result<(), String> {
        let Some(settings) = request["settings"].as_object() else {
            return Err("apply_flag_settings: settings must be an object".into());
        };
        if let Some(model) = settings.get("model").and_then(Value::as_str) {
            self.model = Some(model.to_owned());
        }
        merge(&mut self.flags, &Value::Object(settings.clone()));
        if let Value::Object(flags) = &mut self.flags {
            flags.retain(|_, value| !value.is_null());
        }
        Ok(())
    }

    /// `get_settings`: the settings files, the least specific first, and what they come to.
    fn settings(&self) -> Value {
        let mut effective = Value::Object(serde_json::Map::new());
        let mut sources = self
            .harness
            .permissions()
            .settings_sources()
            .into_iter()
            .map(|(source, settings)| {
                merge(&mut effective, &settings);
                let name = match source {
                    Source::User => "userSettings",
                    Source::Project => "projectSettings",
                    Source::Local => "localSettings",
                    Source::Cli => "flagSettings",
                };
                json!({ "source": name, "settings": settings })
            })
            .collect::<Vec<_>>();
        if self
            .flags
            .as_object()
            .is_some_and(|flags| !flags.is_empty())
        {
            merge(&mut effective, &self.flags);
            sources.push(json!({ "source": "flagSettings", "settings": self.flags }));
        }
        json!({ "effective": effective, "sources": sources })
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

/// The `serverName` of an MCP request.
fn server_name(request: &Value) -> Result<&str, String> {
    request["serverName"]
        .as_str()
        .ok_or_else(|| "serverName must be a string".to_owned())
}

/// Lays `over` on `base`, object by object, as the settings levels apply.
fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                merge(base.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
        (base, over) => *base = over.clone(),
    }
}
