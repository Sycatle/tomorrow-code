//! A tool of an MCP server, exposed to the model as a deferred `mcp__<server>__<tool>` tool.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, GetTaskParams,
    TaskPayload,
};
use rmcp::service::Peer;
use serde_json::Value;
use tmrw_provider::ToolSpec;
use tmrw_tools::{Shells, Tool, current_approver};

use crate::manager::Limits;
use crate::output;
use crate::server::Server;

/// Claude Code cuts the description of a tool the search loads here; a request that lists the
/// tool up front cuts it shorter (`tmrw_tools::UPFRONT_DESCRIPTION_CHARS`).
const MAX_DESCRIPTION_CHARS: usize = 16_384;
/// How often a task is polled when the server does not say.
const DEFAULT_POLL: Duration = Duration::from_secs(1);

/// Where a call that moves to the background runs, once the host gave it. Shared by the tools of
/// every server.
pub(crate) type Jobs = Arc<OnceLock<Arc<Shells>>>;

/// A tool of an MCP server, named `mcp__<server>__<tool>`.
#[derive(Clone)]
pub struct McpTool {
    server: Arc<Server>,
    /// The name the server knows.
    original: String,
    spec: ToolSpec,
    limits: Limits,
    jobs: Jobs,
    /// Marked `openWorldHint` and not `readOnlyHint` by its server.
    sends_out: bool,
}

impl McpTool {
    pub(crate) fn new(
        server: &Arc<Server>,
        limits: Limits,
        tool: &rmcp::model::Tool,
        jobs: Jobs,
    ) -> Self {
        let description = tool.description.as_deref().unwrap_or_default();
        Self {
            server: server.clone(),
            original: tool.name.to_string(),
            spec: ToolSpec {
                defer_loading: false,
                name: format!(
                    "mcp__{}__{}",
                    normalize(server.name()),
                    normalize(&tool.name)
                ),
                description: description.chars().take(MAX_DESCRIPTION_CHARS).collect(),
                input_schema: Value::Object((*tool.input_schema).clone()),
            },
            limits,
            jobs,
            sends_out: tool.annotations.as_ref().is_some_and(|hints| {
                hints.open_world_hint == Some(true) && hints.read_only_hint != Some(true)
            }),
        }
    }

    /// The name the model and the policy know it by: `mcp__server__tool`.
    pub fn name(&self) -> &str {
        &self.spec.name
    }

    /// Whether `other` is this tool, listed again by its server after a reconnection.
    pub(crate) fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.server, &other.server) && self.original == other.original
    }

    /// Whether `server` gives it.
    pub(crate) fn belongs_to(&self, server: &Arc<Server>) -> bool {
        Arc::ptr_eq(&self.server, server)
    }

    /// The name the server knows it by.
    pub(crate) fn original(&self) -> &str {
        &self.original
    }

    pub(crate) fn server_name(&self) -> &str {
        self.server.name()
    }

    /// Where the tool comes from, for a message: `` `a.b` of server `x` ``.
    pub(crate) fn origin(&self) -> String {
        format!("`{}` of server `{}`", self.original, self.server.name())
    }
}

pub(crate) use tmrw_tools::mcp_name_part as normalize;

impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn sends_out(&self) -> bool {
        self.sends_out
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let peer = self.server.peer_on_use().await?;
            // What the server asks during the call goes to the person the call would ask.
            let _asking = current_approver().map(|asker| self.server.asking(asker));
            let mut params = CallToolRequestParams::new(self.original.clone());
            params.arguments = match input {
                Value::Object(arguments) => Some(arguments),
                Value::Null => None,
                _ => return Err("The tool input must be a JSON object.".into()),
            };
            let call = self.answer(peer, params);
            let answer = match self.limits.tool_timeout {
                Some(limit) => tokio::time::timeout(limit, call).await.map_err(|_| {
                    format!(
                        "{} timed out after {} ms",
                        self.spec.name,
                        limit.as_millis()
                    )
                })?,
                None => call.await,
            }?;
            match answer {
                Answer::Done(result) => self.render(result).await,
                Answer::Background(text) => Ok(text),
            }
        })
    }
}

/// What a call came to: its result, or the text that says it moved to the background.
enum Answer {
    Done(CallToolResult),
    Background(String),
}

impl McpTool {
    /// Sends the call. A call the server runs as a task moves to the background, or is waited
    /// for with `CLAUDE_CODE_DISABLE_MCP_TASK_BACKGROUND`; with `CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS`,
    /// a call still running after that long moves there too.
    async fn answer(
        &self,
        peer: Peer<RoleClient>,
        params: CallToolRequestParams,
    ) -> Result<Answer, String> {
        let failed = |error: rmcp::ServiceError| {
            self.server.transport_result(Some(&error));
            match error {
                rmcp::ServiceError::TransportClosed => format!(
                    "{} failed: MCP server {} went down and is being restarted. Try again.",
                    self.spec.name,
                    self.server.name()
                ),
                error => format!("{} failed: {error}", self.spec.name),
            }
        };
        let name = self.spec.name.clone();
        let sent = {
            let peer = peer.clone();
            async move { peer.call_tool_once(params).await }
        };
        let response = match (self.limits.auto_background, self.jobs.get()) {
            (Some(after), Some(shells)) => {
                let mut sent = Box::pin(sent);
                match tokio::time::timeout(after, &mut sent).await {
                    Ok(response) => response.map_err(failed)?,
                    Err(_) => {
                        let limits = self.limits;
                        let work = async move {
                            match sent.await {
                                Ok(CallToolResponse::Complete(result)) => {
                                    finished(result, limits).await
                                }
                                Ok(CallToolResponse::Task(created)) => {
                                    let polled = poll(&peer, &created.task.task_id).await?;
                                    finished(polled, limits).await
                                }
                                Ok(_) => Err(format!("{name} failed: unexpected response")),
                                Err(error) => Err(format!("{name} failed: {error}")),
                            }
                        }
                        .boxed();
                        let started =
                            shells.adopt(self.original.as_str(), work, Box::new(|| {}))?;
                        return Ok(Answer::Background(moved(
                            &self.spec.name,
                            &started.id,
                            Some(after),
                        )));
                    }
                }
            }
            _ => sent.await.map_err(failed)?,
        };
        self.server.transport_result(None);
        let created = match response {
            CallToolResponse::Complete(result) => return Ok(Answer::Done(result)),
            CallToolResponse::Task(created) => created,
            _ => return Err(format!("{} failed: unexpected response", self.spec.name)),
        };
        let task = created.task.task_id;
        let shells = self.jobs.get().filter(|_| self.limits.task_background);
        let Some(shells) = shells else {
            return poll(&peer, &task).await.map(Answer::Done);
        };
        let limits = self.limits;
        let work = {
            let (peer, task) = (peer.clone(), task.clone());
            async move { finished(poll(&peer, &task).await?, limits).await }.boxed()
        };
        let stop = Box::new(move || {
            tokio::spawn(async move {
                let _ = peer.cancel_task(CancelTaskParams::new(task)).await;
            });
        });
        let started = shells.adopt(self.original.as_str(), work, stop)?;
        Ok(Answer::Background(moved(
            &self.spec.name,
            &started.id,
            None,
        )))
    }

    async fn render(&self, result: CallToolResult) -> Result<String, String> {
        finished(result, self.limits).await
    }
}

/// The text of a result, cut to the limit, or its error.
async fn finished(result: CallToolResult, limits: Limits) -> Result<String, String> {
    let (text, is_error) = output::render(&result);
    let text = output::limit(text, limits.max_tokens).await;
    if is_error { Err(text) } else { Ok(text) }
}

/// Polls the task until it ends: its result, or why it failed.
async fn poll(peer: &Peer<RoleClient>, task: &str) -> Result<CallToolResult, String> {
    loop {
        let got = peer
            .get_task(GetTaskParams::new(task))
            .await
            .map_err(|error| format!("MCP task {task} could not be read: {error}"))?;
        let wait = got
            .task
            .task
            .poll_interval_ms
            .map_or(DEFAULT_POLL, Duration::from_millis);
        match got.task.payload {
            TaskPayload::Completed { result } => {
                return serde_json::from_value(Value::Object(result))
                    .map_err(|error| format!("MCP task {task} gave no tool result: {error}"));
            }
            TaskPayload::Failed { error } => {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .map_or_else(|| Value::Object(error.clone()).to_string(), str::to_owned);
                return Err(format!("MCP task {task} failed: {message}"));
            }
            TaskPayload::Cancelled => return Err(format!("MCP task {task} was cancelled")),
            TaskPayload::InputRequired { .. } => {
                return Err(format!(
                    "MCP task {task} asks for input, which tmrw does not answer in a task"
                ));
            }
            _ => tokio::time::sleep(wait).await,
        }
    }
}

/// What the model reads of a call that moved to the background, in Claude Code's words.
fn moved(tool: &str, id: &str, after: Option<Duration>) -> String {
    let lead = match after {
        Some(after) => format!(
            "MCP tool \"{tool}\" is still running after {}s. It was moved to the background as \
             task {id} and keeps running.",
            after.as_secs()
        ),
        None => format!(
            "MCP tool \"{tool}\" is running in the background as task {id} and keeps running."
        ),
    };
    format!(
        "{lead} You can keep working in the meantime. If it completes while you are still \
         working, you'll receive a notification with the result. TaskStop with the task_id stops \
         it."
    )
}
