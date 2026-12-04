//! `tmrw acp`: tmrw as an ACP agent on stdio, for Zed and the other clients (ADR 0011). A client
//! opens sessions (`session/new`), each a session of the core in this process as `-p` runs one;
//! a `session/prompt` is a turn, whose events go out as `session/update` notifications.

mod client_mcp;
mod controls;
mod permission;
mod prompt;
pub(crate) mod rpc;
mod updates;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_core::{Command, Event};
use tmrw_provider::{Message, Provider};
use tmrw_store::{Journal, SessionSummary};
use tmrw_tui::{SessionHost, Switch};
use tokio::sync::mpsc;

use crate::options::{RunOptions, SessionChoice};
use crate::session::{Audience, Connection, Ending, Env, Harness, SessionPlan, Started, Startup};
use controls::Controls;
use prompt::ClientPrompt;
pub use rpc::Error;
use rpc::{Connection as Rpc, Incoming, Peer};
use updates::{Updates, stop_reason};

/// A session a client asks to open: a new one, or one of the journal resumed or forked.
pub struct ClientSession {
    pub cwd: PathBuf,
    pub choice: SessionChoice,
    pub fork: bool,
    /// The `--mcp-config` documents of the servers the client gave.
    pub mcp: Vec<String>,
    pub add_dirs: Vec<PathBuf>,
}

impl ClientSession {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            choice: SessionChoice::New(None),
            fork: false,
            mcp: Vec::new(),
            add_dirs: Vec::new(),
        }
    }
}

/// How a session of the core is opened for a client.
pub trait Launch: Send + Sync + 'static {
    /// A session as `request` says, with the messages it goes on from, or why it cannot start.
    fn open_with(
        &self,
        request: ClientSession,
    ) -> BoxFuture<'_, Result<(Started, Vec<Message>), String>>;

    /// The sessions of the journal that worked in `cwd`, the most recent first, `skip` of them
    /// left out and at most `take` given.
    fn list(&self, cwd: &str, skip: usize, take: usize) -> Result<Vec<SessionSummary>, String>;

    /// A new session working in `cwd`, or why it cannot start.
    fn open(&self, cwd: PathBuf) -> BoxFuture<'_, Result<Started, String>> {
        Box::pin(async move {
            self.open_with(ClientSession::new(cwd))
                .await
                .map(|(started, _)| started)
        })
    }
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
    fn open_with(
        &self,
        request: ClientSession,
    ) -> BoxFuture<'_, Result<(Started, Vec<Message>), String>> {
        Box::pin(async move {
            let options = self.options.for_client(
                request.choice,
                request.fork,
                request.mcp,
                request.add_dirs,
            );
            let env = Env {
                cwd: request.cwd,
                journal: self.journal.clone(),
                stdin: None,
                vars: self.vars.clone(),
                account: self.account.clone(),
                local: self.local,
                trust: Default::default(),
                host: None,
                sdk_mcp: None,
            };
            let plan = SessionPlan::resolve(&options, &env)?;
            let past = plan.past();
            let started = Harness::start(
                &options,
                env,
                plan,
                self.provider.clone(),
                Audience::Terminal,
                Startup::Settled,
            )
            .await
            .map_err(|failure| failure.message)?;
            Ok((started, past))
        })
    }

    fn list(&self, cwd: &str, skip: usize, take: usize) -> Result<Vec<SessionSummary>, String> {
        let journal = Journal::open(&self.journal)
            .map_err(|error| format!("cannot open the journal: {error}"))?;
        let all = journal
            .recent_sessions(cwd, skip + take)
            .map_err(|error| format!("cannot read the journal: {error}"))?;
        Ok(all.into_iter().skip(skip).collect())
    }
}

/// A session a client opened.
struct Live {
    id: String,
    commands: Mutex<mpsc::Sender<Command>>,
    /// Opens the session again on another model.
    host: Arc<dyn SessionHost>,
    /// The prompts of the MCP servers, which the client runs as commands.
    prompts: tmrw_mcp::Roster,
    events: tokio::sync::Mutex<mpsc::Receiver<Event>>,
    /// `session/cancel` came while the turn ran: it ends as `cancelled`.
    cancelled: AtomicBool,
    harness: Mutex<Option<Harness>>,
    controls: Controls,
    cwd: PathBuf,
    /// The window of the model in tokens, once the core told it.
    window: AtomicU64,
    /// What the last call held of the context.
    used: AtomicU64,
    /// The commands the client may type, told after `session/new`.
    slash: Vec<String>,
}

impl Live {
    fn commands(&self) -> mpsc::Sender<Command> {
        self.commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// What opening the session answers.
    fn reply(&self) -> Value {
        json!({
            "sessionId": self.id,
            "modes": self.controls.modes(),
            "models": self.controls.models(),
            "configOptions": self.controls.options(),
        })
    }
}

/// The title of a listed session: the name it was given, the small model's, or its first prompt.
fn title(session: &SessionSummary) -> String {
    session.title()
}

struct State {
    launch: Arc<dyn Launch>,
    sessions: Mutex<HashMap<String, Arc<Live>>>,
    /// The client announced `fs.writeTextFile`.
    writes_files: AtomicBool,
}

impl State {
    fn session(&self, id: &str) -> Result<Arc<Live>, Error> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions
            .get(id)
            .cloned()
            .ok_or_else(|| Error::invalid_params(format!("unknown session {id}")))
    }

    /// Opens, resumes or forks a session as `request` (a `session/new`, `load`, `resume` or
    /// `fork`) says; with `replay` the past of the session is told to the client first.
    async fn open(
        &self,
        request: &Value,
        client: &Peer,
        choice: SessionChoice,
        fork: bool,
        replay: bool,
    ) -> Result<Value, Error> {
        if let SessionChoice::Resume(id) = &choice
            && !fork
            && let Ok(live) = self.session(id)
        {
            return Ok(live.reply());
        }
        let mut open = ClientSession::new(
            request["cwd"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_default(),
        );
        open.choice = choice;
        open.fork = fork;
        open.mcp = client_mcp::config(&request["mcpServers"]);
        open.add_dirs = request["additionalDirectories"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|dir| dir.as_str().map(PathBuf::from))
            .collect();
        let (started, past) = self.launch.open_with(open).await.map_err(Error::internal)?;
        let Started {
            harness,
            connection: Connection { commands, events },
            info,
            ..
        } = started;
        let host = harness.host();
        let controls = Controls::new(harness.permissions(), &info, host.models());
        let prompts = harness.mcp_control().roster();
        let _ = commands.send(Command::Context).await;
        let live = Arc::new(Live {
            id: info.id.clone(),
            controls,
            cwd: PathBuf::from(&info.cwd),
            window: AtomicU64::new(0),
            used: AtomicU64::new(0),
            slash: info.slash_commands.clone(),
            commands: Mutex::new(commands),
            host,
            prompts,
            events: tokio::sync::Mutex::new(events),
            cancelled: AtomicBool::new(false),
            harness: Mutex::new(Some(harness)),
        });
        if replay {
            let mut updates = Updates::default();
            for message in &past {
                for update in updates.replayed(message) {
                    notify(client, &live.id, update)?;
                }
            }
        }
        let reply = live.reply();
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(info.id.clone(), live);
        Ok(reply)
    }

    /// `session/list`: the sessions of the journal that worked in the folder, 50 to a page; the
    /// cursor is the number already given.
    fn list(&self, request: &Value) -> Result<Value, Error> {
        const PAGE: usize = 50;
        let cwd = match request["cwd"].as_str() {
            Some(cwd) => cwd.to_owned(),
            None => std::env::current_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
        };
        let skip = request["cursor"]
            .as_str()
            .and_then(|cursor| cursor.parse::<usize>().ok())
            .unwrap_or(0);
        let mut found = self
            .launch
            .list(&cwd, skip, PAGE + 1)
            .map_err(Error::internal)?;
        let more = found.len() > PAGE;
        found.truncate(PAGE);
        let sessions: Vec<Value> = found
            .iter()
            .map(|session| {
                json!({
                    "sessionId": session.id,
                    "cwd": cwd,
                    "title": title(session),
                    "updatedAt": jiff::Timestamp::from_millisecond(session.last_message_ms)
                        .map(|at| at.to_string())
                        .unwrap_or_default(),
                })
            })
            .collect();
        let mut reply = json!({ "sessions": sessions });
        if more {
            reply["nextCursor"] = json!((skip + PAGE).to_string());
        }
        Ok(reply)
    }

    /// `session/close`: the session ends, its work stays in the journal.
    async fn end(&self, request: &Value) -> Result<Value, Error> {
        let id = request["sessionId"].as_str().unwrap_or_default();
        let live = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id)
            .ok_or_else(|| Error::invalid_params(format!("unknown session {id}")))?;
        let _ = live.commands().send(Command::Interrupt).await;
        let harness = live
            .harness
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(harness) = harness {
            harness.shutdown(Ending::Other).await;
        }
        Ok(json!({}))
    }

    /// Tells the commands of the session `id` to the client.
    fn announce(&self, client: &Peer, id: &str) {
        let Ok(live) = self.session(id) else { return };
        let commands: Vec<Value> = live
            .slash
            .iter()
            .map(|name| json!({ "name": name.trim_start_matches('/'), "description": name }))
            .chain(live.prompts.prompt_commands().into_iter().map(|prompt| {
                let mut command = json!({ "name": prompt.name, "description": prompt.description });
                if !prompt.arguments.is_empty() {
                    command["input"] = json!({ "hint": prompt.arguments.join(" ") });
                }
                command
            }))
            .collect();
        let _ = notify(
            client,
            id,
            json!({ "sessionUpdate": "available_commands_update", "availableCommands": commands }),
        );
    }

    fn set_mode(&self, request: &Value, client: &Peer) -> Result<Value, Error> {
        let live = self.session(request["sessionId"].as_str().unwrap_or_default())?;
        live.controls
            .set_mode(request["modeId"].as_str().unwrap_or_default())?;
        if let Some(update) = live.controls.mode_change() {
            notify(client, &live.id, update)?;
        }
        Ok(json!({}))
    }

    async fn set_option(&self, request: &Value, client: &Peer) -> Result<Value, Error> {
        let live = self.session(request["sessionId"].as_str().unwrap_or_default())?;
        let option = request["configId"].as_str().unwrap_or_default();
        let value = request["value"].as_str().unwrap_or_default();
        if option == "model" {
            self.switch_model(&live, value).await?;
        }
        if let Some(effort) = live.controls.set_option(option, value)? {
            let _ = live.commands().send(Command::Effort { effort }).await;
        }
        let options = live.controls.options();
        notify(
            client,
            &live.id,
            json!({ "sessionUpdate": "config_option_update", "configOptions": options }),
        )?;
        Ok(json!({ "configOptions": options }))
    }

    async fn set_model(&self, request: &Value) -> Result<Value, Error> {
        let live = self.session(request["sessionId"].as_str().unwrap_or_default())?;
        self.switch_model(&live, request["modelId"].as_str().unwrap_or_default())
            .await?;
        Ok(json!({}))
    }

    /// The same conversation, answered by `model` from the next turn on.
    async fn switch_model(&self, live: &Live, model: &str) -> Result<(), Error> {
        live.controls.check_model(model)?;
        if live.controls.is_current(model) {
            return Ok(());
        }
        let mut events = live
            .events
            .try_lock()
            .map_err(|_| Error::invalid_params("a turn is running"))?;
        let opened = live
            .host
            .open(Switch::Model(model.to_owned()))
            .await
            .map_err(Error::invalid_params)?;
        let _ = opened.commands.send(Command::Context).await;
        *events = opened.events;
        *live.commands.lock().unwrap_or_else(|e| e.into_inner()) = opened.commands;
        live.controls.use_model(model);
        Ok(())
    }

    /// After an edit the core ran: the file as it is now, for the client that holds it open.
    fn push_file(&self, live: &Live, client: &Peer, path: &str) {
        if !self.writes_files.load(Ordering::SeqCst) {
            return;
        }
        let path = live.cwd.join(path);
        let (client, session) = (client.clone(), live.id.clone());
        tokio::spawn(async move {
            if let Ok(content) = tokio::fs::read_to_string(&path).await {
                let _ = client
                    .request(
                        "fs/write_text_file",
                        json!({ "sessionId": session, "path": path, "content": content }),
                    )
                    .await;
            }
        });
    }

    /// Runs one turn of `live` for the prompt `request`, telling it to the client as it goes.
    async fn turn(&self, request: &Value, client: &Peer) -> Result<Value, Error> {
        let live = self.session(request["sessionId"].as_str().unwrap_or_default())?;
        let ClientPrompt { mut text, images } = ClientPrompt::read(&request["prompt"]);
        if let Some(Ok(prompt)) = live.prompts.run_prompt(&text).await {
            text = prompt;
        }
        live.cancelled.store(false, Ordering::SeqCst);
        let mut events = live.events.lock().await;
        live.commands()
            .send(Command::Prompt { text, images })
            .await
            .map_err(|_| Error::internal("the session has ended"))?;
        let mut updates = Updates::default();
        let mut edits: HashMap<String, String> = HashMap::new();
        while let Some(event) = events.recv().await {
            for update in updates.of(&event) {
                notify(client, &live.id, update)?;
            }
            if let Some(update) = live.controls.mode_change() {
                notify(client, &live.id, update)?;
            }
            match &event {
                Event::Context { report, .. } => live.window.store(report.window, Ordering::SeqCst),
                Event::ToolCall {
                    id, name, input, ..
                } if updates::edits(name) => {
                    if let Some(path) = updates::path_of(input) {
                        edits.insert(id.clone(), path.to_owned());
                    }
                }
                Event::ToolResult {
                    id,
                    is_error: false,
                    ..
                } => {
                    if let Some(path) = edits.remove(id) {
                        self.push_file(&live, client, &path);
                    }
                }
                Event::AssistantMessage {
                    session_id, usage, ..
                } if session_id.0 == live.id => {
                    let used = usage.context_tokens();
                    live.used.store(used, Ordering::SeqCst);
                    let size = live.window.load(Ordering::SeqCst).max(used).max(1);
                    notify(
                        client,
                        &live.id,
                        json!({ "sessionUpdate": "usage_update", "used": used, "size": size }),
                    )?;
                }
                Event::Cost { session_id, cost } if session_id.0 == live.id => notify(
                    client,
                    &live.id,
                    json!({
                        "sessionUpdate": "usage_update",
                        "used": live.used.load(Ordering::SeqCst),
                        "size": live.window.load(Ordering::SeqCst).max(1),
                        "cost": { "amount": cost.spent_usd(), "currency": "USD" },
                    }),
                )?,
                _ => {}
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
                    let answer = permission::answer(
                        client,
                        live.controls.permissions(),
                        &live.id,
                        id,
                        call.as_deref(),
                        question,
                    )
                    .await;
                    let _ = live
                        .commands()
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
        let _ = live.commands().send(Command::Interrupt).await;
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

fn initialize(_params: &Value) -> Value {
    json!({
        "protocolVersion": 1,
        "agentInfo": { "name": "tmrw", "title": "Tomorrow Code", "version": env!("CARGO_PKG_VERSION") },
        "agentCapabilities": {
            "loadSession": true,
            "sessionCapabilities": { "list": {}, "resume": {}, "close": {}, "fork": {} },
            "promptCapabilities": { "image": true, "audio": false, "embeddedContext": true },
            "mcpCapabilities": { "http": true, "sse": true },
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
    serve_on(
        launch,
        tokio::io::BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await
}

/// Serves ACP on `reader` and `writer` until the client closes them.
///
/// # Errors
/// The connection failed.
pub async fn serve_on<R, W>(launch: Arc<dyn Launch>, reader: R, writer: W) -> Result<(), Error>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let state = Arc::new(State {
        launch,
        sessions: Mutex::new(HashMap::new()),
        writes_files: AtomicBool::new(false),
    });
    let mut rpc = Rpc::new(reader, writer);
    let peer = rpc.peer();
    while let Some(incoming) = rpc.next().await {
        match incoming {
            Incoming::Request { id, method, params } => match method.as_str() {
                "initialize" => {
                    state.writes_files.store(
                        params["clientCapabilities"]["fs"]["writeTextFile"] == true,
                        Ordering::SeqCst,
                    );
                    peer.respond(id, Ok(initialize(&params)))
                }
                "authenticate" => peer.respond(id, Ok(json!({}))),
                "session/list" => peer.respond(id, state.list(&params)),
                "session/close" => {
                    let (state, peer) = (state.clone(), peer.clone());
                    tokio::spawn(async move { peer.respond(id, state.end(&params).await) });
                }
                "session/new"
                | "session/load"
                | "session/resume"
                | "session/fork"
                | "unstable_forkSession" => {
                    let (state, peer) = (state.clone(), peer.clone());
                    tokio::spawn(async move {
                        let past = SessionChoice::Resume(
                            params["sessionId"].as_str().unwrap_or_default().to_owned(),
                        );
                        let opened = match method.as_str() {
                            "session/new" => {
                                state
                                    .open(&params, &peer, SessionChoice::New(None), false, false)
                                    .await
                            }
                            "session/load" => state.open(&params, &peer, past, false, true).await,
                            "session/resume" => {
                                state.open(&params, &peer, past, false, false).await
                            }
                            _ => state.open(&params, &peer, past, true, false).await,
                        };
                        let session = opened.as_ref().ok().map(|r| r["sessionId"].clone());
                        peer.respond(id, opened);
                        if let Some(session) = session.as_ref().and_then(Value::as_str) {
                            state.announce(&peer, session);
                        }
                    });
                }
                "session/set_mode" => peer.respond(id, state.set_mode(&params, &peer)),
                "session/set_model" => {
                    let (state, peer) = (state.clone(), peer.clone());
                    tokio::spawn(async move { peer.respond(id, state.set_model(&params).await) });
                }
                "session/set_config_option" => {
                    let (state, peer) = (state.clone(), peer.clone());
                    tokio::spawn(async move {
                        peer.respond(id, state.set_option(&params, &peer).await)
                    });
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
