//! `tmrw acp`: tmrw as an ACP agent on stdio, for Zed and the other clients (ADR 0011). A client
//! opens sessions (`session/new`), each a session of the core in this process as `-p` runs one;
//! a `session/prompt` is a turn, whose events go out as `session/update` notifications.

mod prompt;
pub(crate) mod rpc;
mod updates;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_core::{Command, Event};
use tmrw_provider::Provider;
use tmrw_tools::{Answer, Topic};
use tokio::sync::mpsc;

use crate::options::RunOptions;
use crate::session::{Audience, Connection, Ending, Env, Harness, SessionPlan, Started, Startup};
use prompt::ClientPrompt;
pub use rpc::Error;
use rpc::{Connection as Rpc, Incoming, Peer};
use updates::{Updates, stop_reason};

/// How a session of the core is opened for a client.
pub trait Launch: Send + Sync + 'static {
    /// A session working in `cwd`, or why it cannot start.
    fn open(&self, cwd: PathBuf) -> BoxFuture<'_, Result<Started, String>>;
}

/// Sessions of this process, started with the options of the command line.
pub struct Local {
    options: RunOptions,
    journal: PathBuf,
    vars: HashMap<String, String>,
    account: Option<String>,
    local: bool,
    provider: Arc<dyn Provider>,
}

impl Local {
    pub fn new(options: RunOptions, env: Env, provider: Arc<dyn Provider>) -> Self {
        Self {
            options,
            journal: env.journal,
            vars: env.vars,
            account: env.account,
            local: env.local,
            provider,
        }
    }
}

impl Launch for Local {
    fn open(&self, cwd: PathBuf) -> BoxFuture<'_, Result<Started, String>> {
        Box::pin(async move {
            let env = Env {
                cwd,
                journal: self.journal.clone(),
                stdin: None,
                vars: self.vars.clone(),
                account: self.account.clone(),
                local: self.local,
                trust: Default::default(),
                host: None,
            };
            let plan = SessionPlan::resolve(&self.options, &env)?;
            Harness::start(
                &self.options,
                env,
                plan,
                self.provider.clone(),
                Audience::Terminal,
                Startup::Settled,
            )
            .await
            .map_err(|failure| failure.message)
        })
    }
}

/// A session a client opened.
struct Live {
    id: String,
    commands: mpsc::Sender<Command>,
    events: tokio::sync::Mutex<mpsc::Receiver<Event>>,
    /// `session/cancel` came while the turn ran: it ends as `cancelled`.
    cancelled: AtomicBool,
    harness: Mutex<Option<Harness>>,
}

struct State {
    launch: Arc<dyn Launch>,
    sessions: Mutex<HashMap<String, Arc<Live>>>,
}

impl State {
    fn session(&self, id: &str) -> Result<Arc<Live>, Error> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions
            .get(id)
            .cloned()
            .ok_or_else(|| Error::invalid_params(format!("unknown session {id}")))
    }

    async fn open(&self, request: &Value) -> Result<Value, Error> {
        let cwd = request["cwd"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_default();
        let started = self.launch.open(cwd).await.map_err(Error::internal)?;
        let Started {
            harness,
            connection: Connection { commands, events },
            info,
            ..
        } = started;
        let live = Live {
            id: info.id.clone(),
            commands,
            events: tokio::sync::Mutex::new(events),
            cancelled: AtomicBool::new(false),
            harness: Mutex::new(Some(harness)),
        };
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(info.id.clone(), Arc::new(live));
        Ok(json!({ "sessionId": info.id }))
    }

    /// Runs one turn of `live` for the prompt `request`, telling it to the client as it goes.
    async fn turn(&self, request: &Value, client: &Peer) -> Result<Value, Error> {
        let live = self.session(request["sessionId"].as_str().unwrap_or_default())?;
        let ClientPrompt { text, images } = ClientPrompt::read(&request["prompt"]);
        live.cancelled.store(false, Ordering::SeqCst);
        let mut events = live.events.lock().await;
        live.commands
            .send(Command::Prompt { text, images })
            .await
            .map_err(|_| Error::internal("the session has ended"))?;
        let mut updates = Updates::default();
        while let Some(event) = events.recv().await {
            for update in updates.of(&event) {
                notify(client, &live.id, update)?;
            }
            match &event {
                Event::TurnEnd {
                    session_id,
                    stop_reason: reason,
                    ..
                } if session_id.0 == live.id => {
                    let reason = match live.cancelled.load(Ordering::SeqCst) {
                        true => "cancelled",
                        false => stop_reason(reason),
                    };
                    return Ok(json!({ "stopReason": reason }));
                }
                Event::Interrupted { session_id, .. } if session_id.0 == live.id => {
                    return Ok(json!({ "stopReason": "cancelled" }));
                }
                Event::PromptStopped { message, .. } => {
                    notify(
                        client,
                        &live.id,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": message },
                        }),
                    )?;
                    return Ok(json!({ "stopReason": "end_turn" }));
                }
                Event::Error { message, .. } => {
                    return Err(Error::internal(message.clone()));
                }
                Event::PermissionRequest {
                    id, question, call, ..
                } => {
                    let allowed = ask(client, &live.id, id, call.as_deref(), question).await?;
                    let answer = match allowed && question.accepts(&Answer::Allow) {
                        true => Answer::Allow,
                        false => Answer::Deny { instruction: None },
                    };
                    let _ = live
                        .commands
                        .send(Command::Permission {
                            id: id.clone(),
                            answer,
                        })
                        .await;
                }
                _ => {}
            }
        }
        Err(Error::internal("the session has ended"))
    }

    async fn cancel(&self, id: &str) {
        let Ok(live) = self.session(id) else { return };
        live.cancelled.store(true, Ordering::SeqCst);
        let _ = live.commands.send(Command::Interrupt).await;
    }

    async fn close(&self) {
        let sessions =
            std::mem::take(&mut *self.sessions.lock().unwrap_or_else(|e| e.into_inner()));
        for live in sessions.into_values() {
            let harness = live
                .harness
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(harness) = harness {
                harness.shutdown(Ending::Other).await;
            }
        }
    }
}

fn notify(client: &Peer, session: &str, update: Value) -> Result<(), Error> {
    client.notify(
        "session/update",
        json!({ "sessionId": session, "update": update }),
    )
}

/// Asks the client whether the call may run.
async fn ask(
    client: &Peer,
    session: &str,
    id: &str,
    call: Option<&str>,
    question: &tmrw_tools::Question,
) -> Result<bool, Error> {
    let title = match &question.topic {
        Topic::Call { summary, .. } => format!("{} {summary}", question.tool),
        _ => question.tool.clone(),
    };
    let request = json!({
        "sessionId": session,
        "toolCall": { "toolCallId": call.unwrap_or(id), "title": title },
        "options": [
            { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
            { "optionId": "reject", "name": "Reject", "kind": "reject_once" },
        ],
    });
    let outcome = client
        .request("session/request_permission", request)
        .await?;
    Ok(outcome["outcome"]["outcome"] == "selected" && outcome["outcome"]["optionId"] == "allow")
}

fn initialize() -> Value {
    json!({
        "protocolVersion": 1,
        "agentInfo": { "name": "tmrw", "title": "Tomorrow Code", "version": env!("CARGO_PKG_VERSION") },
        "agentCapabilities": {
            "loadSession": false,
            "promptCapabilities": { "image": true, "audio": false, "embeddedContext": true },
            "mcpCapabilities": { "http": true, "sse": false },
        },
        "authMethods": [{
            "id": "tmrw-login",
            "name": "Log in with tmrw",
            "description": "Run `tmrw login` in a terminal",
            "type": "terminal",
            "args": ["login"],
        }],
    })
}

/// Serves ACP on stdin and stdout until the client closes them.
///
/// # Errors
/// The connection failed.
pub async fn serve(launch: Arc<dyn Launch>) -> Result<(), Error> {
    let state = Arc::new(State {
        launch,
        sessions: Mutex::new(HashMap::new()),
    });
    let mut rpc = Rpc::new(
        tokio::io::BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    );
    let peer = rpc.peer();
    while let Some(incoming) = rpc.next().await {
        match incoming {
            Incoming::Request { id, method, params } => match method.as_str() {
                "initialize" => peer.respond(id, Ok(initialize())),
                "authenticate" => peer.respond(id, Ok(json!({}))),
                "session/new" => {
                    let (state, peer) = (state.clone(), peer.clone());
                    tokio::spawn(async move { peer.respond(id, state.open(&params).await) });
                }
                // The turn runs beside the connection, which must go on reading `session/cancel`.
                "session/prompt" => {
                    let (state, peer) = (state.clone(), peer.clone());
                    tokio::spawn(async move {
                        let done = state.turn(&params, &peer).await;
                        peer.respond(id, done);
                    });
                }
                _ => peer.method_not_found(id, &method),
            },
            Incoming::Notification { method, params } => {
                if method == "session/cancel" {
                    let session = params["sessionId"].as_str().unwrap_or_default();
                    state.cancel(session).await;
                }
            }
        }
    }
    state.close().await;
    Ok(())
}
