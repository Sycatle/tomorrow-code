//! One executor behind its ACP adapter: `initialize`, `session/new`, `session/prompt` and
//! `session/cancel`, the updates of the adapter turned into the text of the turn, its permission
//! requests judged by the policy of tmrw.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_core::{Executor, ExecutorEnd, TurnIo};
use tmrw_provider::{StopReason, Usage};
use tokio::io::BufReader;
use tokio::process::{ChildStdin, ChildStdout};

use super::Target;
use super::confine::{Confine, Started};
use super::headless;
use crate::acp::agent::rpc::{Connection, Incoming, Peer};

/// The longest piece of an answer taken from one update.
const CHUNK_MAX: usize = 16 * 1024;
const STARTUP: Duration = Duration::from_secs(30);

/// Whether the executor may make a call: the rules, the hooks, the judge, then the person or
/// the inbox. `call` is the `toolCall` of `session/request_permission`.
pub trait Authority: Send + Sync {
    fn permit(&self, call: Value) -> BoxFuture<'static, bool>;
}

/// What a turn gathers from the adapter.
#[derive(Default)]
struct Turn {
    text: String,
    cost_usd: Option<f64>,
    context_tokens: Option<u64>,
}

struct Live {
    _process: Started,
    conn: Connection<BufReader<ChildStdout>>,
    peer: Peer,
    session: String,
}

enum Mode {
    Fresh,
    Acp(Box<Live>),
    Headless,
}

/// The executor of a model: ACP when the adapter works, headless when it does not.
pub(crate) struct Delegate {
    target: Target,
    confine: Arc<Confine>,
    authority: Arc<dyn Authority>,
    mode: Mode,
}

impl Delegate {
    pub(crate) fn new(
        target: Target,
        confine: Arc<Confine>,
        authority: Arc<dyn Authority>,
    ) -> Self {
        Self {
            target,
            confine,
            authority,
            mode: Mode::Fresh,
        }
    }

    async fn connect(&self, io: &mut dyn TurnIo) -> Result<Live, String> {
        let command = self.target.spec.command(&self.target.name);
        if !headless::on_path(&command) {
            return Err(self.target.install());
        }
        let env: Vec<_> = self.target.spec.env.clone().into_iter().collect();
        let mut process = self
            .confine
            .start(&command, &self.target.spec.args, &env)
            .await
            .map_err(|error| format!("cannot start '{command}': {error}"))?;
        let stdin: ChildStdin = process.child.stdin.take().ok_or("no stdin")?;
        let stdout = process.child.stdout.take().ok_or("no stdout")?;
        let conn = Connection::new(BufReader::new(stdout), stdin);
        let peer = conn.peer();
        let mut live = Live {
            _process: process,
            conn,
            peer,
            session: String::new(),
        };
        let mut turn = Turn::default();
        // The adapter does the files and the commands itself, inside the sandbox: the client
        // offers neither.
        let init = json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
            },
        });
        let started = async {
            live.call("initialize", init, &mut turn, io, &*self.authority)
                .await?;
            let new = json!({ "cwd": self.confine.cwd(), "mcpServers": [] });
            let created = live
                .call("session/new", new, &mut turn, io, &*self.authority)
                .await?;
            created["sessionId"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| "session/new gave no sessionId".to_owned())
        };
        live.session = tokio::time::timeout(STARTUP, started)
            .await
            .map_err(|_| "the adapter did not answer initialize in time".to_owned())??;
        if !self.target.model.is_empty() {
            // Best effort: an adapter that cannot switch models keeps its own.
            let set = json!({ "sessionId": live.session, "modelId": self.target.model });
            let _ = live
                .call("session/set_model", set, &mut turn, io, &*self.authority)
                .await;
        }
        Ok(live)
    }

    async fn prompt(&self, live: &mut Live, prompt: String, io: &mut dyn TurnIo) -> ExecutorEnd {
        let sent = prompt.chars().count() as u64;
        let params = json!({
            "sessionId": live.session,
            "prompt": [{ "type": "text", "text": prompt }],
        });
        let mut turn = Turn::default();
        let result = live
            .call("session/prompt", params, &mut turn, io, &*self.authority)
            .await;
        let usage = Usage {
            input_tokens: turn.context_tokens.unwrap_or(sent / 4),
            output_tokens: turn.text.chars().count() as u64 / 4,
            ..Usage::default()
        };
        let (stop_reason, error) = match result {
            Ok(answer) => (stop_reason(answer["stopReason"].as_str()), None),
            Err(error) => (StopReason::EndTurn, Some(error)),
        };
        ExecutorEnd {
            stop_reason,
            usage,
            cost_usd: turn.cost_usd,
            error,
        }
    }
}

fn stop_reason(reason: Option<&str>) -> StopReason {
    match reason {
        Some("max_tokens" | "max_turn_requests") => StopReason::MaxTokens,
        Some("refusal") => StopReason::Refusal,
        _ => StopReason::EndTurn,
    }
}

impl Live {
    /// Sends a request and serves what the adapter asks meanwhile, until it answers.
    async fn call(
        &mut self,
        method: &str,
        params: Value,
        turn: &mut Turn,
        io: &mut dyn TurnIo,
        authority: &dyn Authority,
    ) -> Result<Value, String> {
        let peer = self.peer.clone();
        let answer = peer.request(method, params);
        tokio::pin!(answer);
        loop {
            tokio::select! {
                answered = &mut answer => return answered.map_err(|error| error.to_string()),
                incoming = self.conn.next() => match incoming {
                    Some(incoming) => turn.serve(&peer, incoming, io, authority).await,
                    None => return Err("the adapter closed its output".into()),
                },
            }
        }
    }
}

impl Turn {
    async fn serve(
        &mut self,
        peer: &Peer,
        incoming: Incoming,
        io: &mut dyn TurnIo,
        authority: &dyn Authority,
    ) {
        match incoming {
            Incoming::Notification { method, params } if method == "session/update" => {
                self.update(&params["update"], io).await;
            }
            Incoming::Request { id, method, params } if method == "session/request_permission" => {
                let allowed = authority.permit(params["toolCall"].clone()).await;
                peer.respond(id, Ok(outcome(&params["options"], allowed)));
            }
            Incoming::Request { id, method, .. } => peer.method_not_found(id, &method),
            Incoming::Notification { .. } => {}
        }
    }

    /// What an update says is data: only the text of the answer, the cost and the usage count.
    async fn update(&mut self, update: &Value, io: &mut dyn TurnIo) {
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") if update["content"]["type"] == "text" => {
                let text = update["content"]["text"].as_str().unwrap_or_default();
                let text = bounded(text);
                self.text.push_str(text);
                io.text(text.to_owned()).await;
            }
            Some("usage_update") => {
                self.context_tokens = update["used"].as_u64().or(self.context_tokens);
                let cost = &update["cost"];
                if cost["currency"] == "USD" {
                    self.cost_usd = cost["amount"].as_f64().or(self.cost_usd);
                }
            }
            _ => {}
        }
    }
}

fn bounded(text: &str) -> &str {
    let mut end = text.len().min(CHUNK_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The option of the adapter that says `allowed`, or a cancellation when it offers none.
fn outcome(options: &Value, allowed: bool) -> Value {
    let wanted = if allowed { "allow" } else { "reject" };
    let chosen = options
        .as_array()
        .into_iter()
        .flatten()
        .filter(|option| {
            option["kind"]
                .as_str()
                .is_some_and(|kind| kind.starts_with(wanted))
        })
        .min_by_key(|option| {
            option["kind"]
                .as_str()
                .is_some_and(|k| k.ends_with("always"))
        })
        .and_then(|option| option["optionId"].as_str());
    match chosen {
        Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
        None => json!({ "outcome": { "outcome": "cancelled" } }),
    }
}

impl Executor for Delegate {
    fn name(&self) -> &str {
        &self.target.name
    }

    fn run<'a>(&'a mut self, prompt: String, io: &'a mut dyn TurnIo) -> BoxFuture<'a, ExecutorEnd> {
        Box::pin(async move {
            if matches!(self.mode, Mode::Fresh) {
                self.mode = match self.connect(io).await {
                    Ok(live) => Mode::Acp(Box::new(live)),
                    Err(reason) => {
                        let line = format!(
                            "headless fallback: {reason}; no permission can be intercepted \
                             during a turn"
                        );
                        tracing::warn!(executor = %self.target.name, "{line}");
                        io.text(format!("[{line}]\n")).await;
                        Mode::Headless
                    }
                };
            }
            match std::mem::replace(&mut self.mode, Mode::Fresh) {
                Mode::Acp(mut live) => {
                    let end = self.prompt(&mut live, prompt, io).await;
                    // An adapter that failed mid-turn is started again for the next one.
                    if end.error.is_none() {
                        self.mode = Mode::Acp(live);
                    }
                    end
                }
                _ => {
                    self.mode = Mode::Headless;
                    headless::run(&self.target, &self.confine, prompt, io).await
                }
            }
        })
    }

    fn interrupt(&mut self) {
        if let Mode::Acp(live) = &self.mode {
            let _ = live
                .peer
                .notify("session/cancel", json!({ "sessionId": live.session }));
        }
    }
}
