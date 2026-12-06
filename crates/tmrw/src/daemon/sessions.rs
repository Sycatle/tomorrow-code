//! The commands that drive background sessions through the daemon: `--bg`, `logs`, `stop`,
//! `rm`, `respawn` and `agents`. `attach` is in [`super::attach`].

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Args;
use serde_json::{Value, json};

use super::jobs::{Launch, short};
use super::{CallError, Client, DaemonPaths};
use crate::cli::Cli;

/// What the prompt read from a pipe may hold.
const STDIN_LIMIT: usize = 1 << 20;
/// How long a client waits for a daemon it started.
const START_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Args)]
pub struct TargetArgs {
    /// The id of the session (or the start of it), or a part of its name
    pub target: String,
    /// The host whose daemon holds the session (see `tmrw remote add`)
    #[arg(long, value_name = "HOST")]
    pub remote: Option<String>,
}

#[derive(Debug, Args)]
pub struct RmArgs {
    /// The id of the session (or the start of it), or a part of its name
    pub target: String,
    /// Remove its git worktree even when it holds commits that are not pushed
    #[arg(long)]
    pub discard_unpushed: bool,
    /// Remove its git worktree even when it holds changes that are not committed
    #[arg(long)]
    pub force_remove_worktree: bool,
}

#[derive(Debug, Args)]
pub struct RespawnArgs {
    /// The id of the session (or the start of it), or a part of its name
    #[arg(required_unless_present = "all")]
    pub target: Option<String>,
    /// Restart every running session
    #[arg(long, conflicts_with = "target")]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct AgentsArgs {
    /// The sessions of the daemon of this host (see `tmrw remote add`)
    #[arg(long, value_name = "HOST")]
    pub remote: Option<String>,
    /// Print the sessions as a JSON array
    #[arg(long)]
    pub json: bool,
    /// The sessions of every folder, not only of the current one
    #[arg(long)]
    pub all: bool,
    /// The sessions of this folder and under it
    #[arg(long, value_name = "PATH", conflicts_with = "all")]
    pub cwd: Option<PathBuf>,
    /// The permission mode of the sessions started from the view
    #[arg(long, value_name = "MODE")]
    pub permission_mode: Option<String>,
    /// The model of the sessions started from the view
    #[arg(long)]
    pub model: Option<String>,
    /// The effort of the sessions started from the view
    #[arg(long)]
    pub effort: Option<String>,
    /// The agent the sessions started from the view run as
    #[arg(long, value_name = "AGENT")]
    pub agent: Option<String>,
    /// Settings (a file or JSON) for the sessions started from the view
    #[arg(long, value_name = "FILE-OR-JSON")]
    pub settings: Option<String>,
    /// Directories the sessions started from the view may reach
    #[arg(long, value_name = "DIRECTORIES", num_args = 1..)]
    pub add_dir: Vec<PathBuf>,
    /// MCP configs for the sessions started from the view
    #[arg(long, value_name = "CONFIGS", num_args = 1..)]
    pub mcp_config: Vec<String>,
}

impl AgentsArgs {
    /// The options of a session started from the view: a git worktree, as Claude Code does by
    /// default, and what the command was given.
    pub fn worker_options(&self) -> Vec<String> {
        let mut options = vec!["--worktree".to_owned()];
        let single = [
            ("--permission-mode", &self.permission_mode),
            ("--model", &self.model),
            ("--effort", &self.effort),
            ("--agent", &self.agent),
            ("--settings", &self.settings),
        ];
        for (flag, value) in single {
            if let Some(value) = value {
                options.push(format!("{flag}={value}"));
            }
        }
        options.extend(
            self.add_dir
                .iter()
                .map(|dir| format!("--add-dir={}", dir.display())),
        );
        options.extend(
            self.mcp_config
                .iter()
                .map(|config| format!("--mcp-config={config}")),
        );
        options
    }
}

/// A client of the daemon, started on demand when there is none.
pub(super) async fn ensure(paths: &DaemonPaths) -> Result<Client, String> {
    if paths.host().is_some() {
        return paths.connect().await.map_err(|error| error.to_string());
    }
    match Client::connect(paths.socket()).await {
        Ok(client) => return checked(client).await,
        Err(CallError::NotRunning) => {}
        Err(error) => return Err(error.to_string()),
    }
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut command = std::process::Command::new(exe);
    command
        .args(["daemon", "run", "--origin", "transient"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
        .spawn()
        .map_err(|error| format!("cannot start the daemon: {error}"))?;
    let deadline = tokio::time::Instant::now() + START_WAIT;
    loop {
        match Client::connect(paths.socket()).await {
            Ok(client) => return checked(client).await,
            Err(CallError::NotRunning) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => return Err(format!("the daemon did not start: {error}")),
        }
    }
}

async fn checked(mut client: Client) -> Result<Client, String> {
    let status = client.hello().await.map_err(|error| error.to_string())?;
    status.check_version()?;
    Ok(client)
}

/// A call to a daemon that must be running already.
pub(crate) async fn call(
    paths: &DaemonPaths,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let mut client = paths.connect().await.map_err(|error| match error {
        CallError::NotRunning => {
            "no daemon running, so no background session. Start one with `tmrw --bg`.".to_owned()
        }
        other => other.to_string(),
    })?;
    client
        .call(method, params)
        .await
        .map_err(|error| error.to_string())
}

/// The options a worker starts with: those of the client, without what the daemon sets.
fn worker_args(args: impl Iterator<Item = String>, prompt: Option<&str>) -> Vec<String> {
    let mut kept = Vec::new();
    let mut args = args.peekable();
    let mut prompt = prompt;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bg" | "--background" | "--fork-session" => {}
            "--resume" | "-r" | "--session-id" | "--name" | "-n" => {
                let _ = args.next_if(|next| !next.starts_with('-'));
            }
            _ if arg.starts_with("--resume=")
                || arg.starts_with("--session-id=")
                || arg.starts_with("--name=") => {}
            _ if prompt == Some(arg.as_str()) => prompt = None,
            _ => kept.push(arg),
        }
    }
    kept
}

/// Variables whose value is a file descriptor of this process: the worker of the daemon would
/// not inherit the descriptor, so the credential they carry would not follow it.
const DESCRIPTOR_CREDENTIALS: [&str; 2] = [
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
];

/// The environment a worker of the daemon starts with: this process's, unless a credential of it
/// would not reach the worker.
///
/// # Errors
/// The sign-in comes from a file descriptor, which the worker does not inherit.
fn worker_env() -> Result<Vec<(String, String)>, String> {
    if let Some(name) = DESCRIPTOR_CREDENTIALS
        .iter()
        .find(|name| std::env::var_os(name).is_some())
    {
        return Err(format!(
            "{name} gives a credential the background session would not inherit: sign in with `tmrw login` or set the key in the environment."
        ));
    }
    Ok(std::env::vars()
        .filter(|(name, _)| name != "TMRW_JOB_ID")
        .collect())
}

/// The prompt from a pipe, with Claude Code's warnings when it cannot be read whole.
fn piped_prompt(err: &mut impl Write) -> Option<String> {
    if std::io::stdin().is_terminal() {
        return None;
    }
    let mut bytes = Vec::new();
    let read = std::io::stdin()
        .take(STDIN_LIMIT as u64 + 1)
        .read_to_end(&mut bytes);
    if let Err(error) = read {
        let _ = writeln!(err, "Warning: stdin could not be read: {error}");
        return None;
    }
    if bytes.len() > STDIN_LIMIT {
        bytes.truncate(STDIN_LIMIT);
        let _ = writeln!(err, "Warning: stdin was truncated to {STDIN_LIMIT} bytes");
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            let _ = writeln!(
                err,
                "Warning: stdin is not valid UTF-8, unreadable bytes were replaced"
            );
            String::from_utf8_lossy(error.as_bytes()).into_owned()
        }
    };
    (!text.trim().is_empty()).then_some(text)
}

/// `tmrw --bg [prompt]`: the session starts in a worker of the daemon and the command returns.
pub async fn background(
    cli: &Cli,
    paths: &DaemonPaths,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let Started { id, host, card } = match start(cli, paths, err, true).await {
        Ok(started) => started,
        Err(code) => return code,
    };
    match host {
        Some(host) => {
            let _ = writeln!(
                out,
                "Started {} on {host}.\n  tmrw agents --remote {host}   follow it\n  tmrw attach {host}            open it",
                short(&id)
            );
        }
        None => {
            let name = card["name"].as_str().unwrap_or_default();
            let short = short(&id);
            let _ = writeln!(
                out,
                "Started {short} ({name}) in the background.\n  tmrw attach {short}   open it\n  tmrw logs {short}     see its output\n  tmrw stop {short}     stop it, the conversation stays"
            );
        }
    }
    0
}

/// `tmrw --host <host> [prompt]` in a terminal: the session starts on the host through the
/// daemon, as `--bg` starts it, and this terminal attaches to it there (here when the route is
/// this machine).
pub async fn on_host(
    cli: &Cli,
    dirs: &tmrw_config::Dirs,
    paths: &DaemonPaths,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let Started { id, host, .. } = match start(cli, paths, err, false).await {
        Ok(started) => started,
        Err(code) => return code,
    };
    let paths = paths.clone().over(dirs, host.as_deref());
    let args = TargetArgs {
        target: id,
        remote: host,
    };
    super::attach::run(&paths, args, out, err).await
}

/// A session the daemon started: its id, the host it runs on (`None` for this machine) and its
/// card.
struct Started {
    id: String,
    host: Option<String>,
    card: Value,
}

/// Starts the session of `cli` in a worker of the daemon, on the host the router chose. The
/// route is shown when `always`, else only when it is not this machine.
async fn start(
    cli: &Cli,
    paths: &DaemonPaths,
    err: &mut impl Write,
    always: bool,
) -> Result<Started, i32> {
    if cli.print || cli.continue_session {
        let _ = writeln!(err, "Error: --bg cannot be used with -p or --continue.");
        return Err(1);
    }
    let prompt = cli.prompt.clone().or_else(|| piped_prompt(err));
    let mut client = match ensure(paths).await {
        Ok(client) => client,
        Err(message) => {
            let _ = writeln!(err, "Error: {message}");
            return Err(1);
        }
    };
    let (id, resume_from) = match cli.resume.as_deref() {
        Some("") => {
            let _ = writeln!(err, "Error: --bg --resume needs the id of a session.");
            return Err(1);
        }
        Some(from) => {
            let running = running_ids(&mut client, from).await;
            let copy = running.is_some();
            let from = running.unwrap_or_else(|| from.to_owned());
            if copy {
                let id = cli.session_id.clone().unwrap_or_else(crate::session::uuid);
                let _ = writeln!(
                    err,
                    "Session {} is running already: started a copy as {}.",
                    short(&from),
                    short(&id)
                );
                (id, Some(from))
            } else {
                (from.clone(), Some(from))
            }
        }
        None => (
            cli.session_id.clone().unwrap_or_else(crate::session::uuid),
            None,
        ),
    };
    let env = match worker_env() {
        Ok(env) => env,
        Err(message) => {
            let _ = writeln!(err, "Error: {message}");
            return Err(1);
        }
    };
    let launch = Launch {
        id: id.clone(),
        name: cli.name.clone(),
        cwd: std::env::current_dir().unwrap_or_default(),
        exe: std::env::current_exe().unwrap_or_default(),
        args: worker_args(std::env::args().skip(1), cli.prompt.as_deref()),
        prompt,
        env,
        resume_from,
    };
    // A new session goes where the router says, shown before it starts; a resumed one stays here.
    let host = match &launch.resume_from {
        Some(_) => None,
        None => match route(&mut client, &launch.cwd, cli.host.as_deref()).await {
            Ok((host, line)) => {
                let host = Some(host).filter(|host| host != crate::projects::LOCAL);
                if always || host.is_some() {
                    let _ = writeln!(err, "{line}");
                }
                host
            }
            Err(message) => {
                let _ = writeln!(err, "Error: {message}");
                return Err(1);
            }
        },
    };
    let started = match &host {
        Some(host) => {
            let params = json!({ "host": host, "launch": launch });
            client.call(super::protocol::SESSION_PLACE, params).await
        }
        None => client.call(super::protocol::JOB_SPAWN, json!(launch)).await,
    };
    match started {
        Ok(card) => Ok(Started { id, host, card }),
        Err(error) => {
            let _ = writeln!(err, "Error: {error}");
            Err(1)
        }
    }
}

/// The host a new session of `cwd` goes to, `chosen` when given, and the line that says why.
async fn route(
    client: &mut Client,
    cwd: &std::path::Path,
    chosen: Option<&str>,
) -> Result<(String, String), String> {
    let params = json!({ "cwd": cwd, "host": chosen });
    let routed = client
        .call(super::protocol::SESSION_ROUTE, params)
        .await
        .map_err(|error| error.to_string())?;
    let host = routed["host"].as_str().unwrap_or(crate::projects::LOCAL);
    let why = routed["why"].as_str().unwrap_or_default();
    let places: Vec<String> = routed["places"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|place| match place["online"].as_bool() {
            Some(true) => format!(
                "{} {} free",
                place["host"].as_str().unwrap_or("?"),
                place["free"]
            ),
            _ => format!("{} offline", place["host"].as_str().unwrap_or("?")),
        })
        .collect();
    Ok((
        host.to_owned(),
        format!(
            "Routed to {host} ({why}); {} — --host <name> to choose.",
            places.join(", ")
        ),
    ))
}

/// Starts `tmrw <args>` as a job of the daemon, named `name`: a command that is not a session
/// (`tmrw workflow --bg`) but takes a place and keeps its output for `tmrw logs`.
pub async fn spawn_command(
    paths: &DaemonPaths,
    name: &str,
    args: Vec<String>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let env = match worker_env() {
        Ok(env) => env,
        Err(message) => {
            let _ = writeln!(err, "Error: {message}");
            return 1;
        }
    };
    let mut client = match ensure(paths).await {
        Ok(client) => client,
        Err(message) => {
            let _ = writeln!(err, "Error: {message}");
            return 1;
        }
    };
    let id = crate::session::uuid();
    let launch = Launch {
        id: id.clone(),
        name: None,
        cwd: std::env::current_dir().unwrap_or_default(),
        exe: std::env::current_exe().unwrap_or_default(),
        args,
        prompt: None,
        env,
        resume_from: None,
    };
    match client.call(super::protocol::JOB_SPAWN, json!(launch)).await {
        Ok(_) => {
            let short = short(&id);
            let _ = writeln!(
                out,
                "Started {short} ({name}) in the background.\n  tmrw logs {short}     see its output\n  tmrw stop {short}     stop it"
            );
            0
        }
        Err(error) => {
            let _ = writeln!(err, "Error: {error}");
            1
        }
    }
}

/// Hands the session `id` of a terminal that closes to a worker of the daemon, which goes on
/// from the journal under the same id. The daemon is started for `/background`, and only found
/// when leaving with work in flight: `Ok(false)` when it does not run then.
///
/// # Errors
/// The daemon refuses the worker, or cannot be started.
pub async fn hand_off(
    paths: &DaemonPaths,
    id: &str,
    prompt: Option<&str>,
    start: bool,
    turn: bool,
) -> Result<bool, String> {
    let mut client = if start {
        ensure(paths).await?
    } else {
        match Client::connect(paths.socket()).await {
            Ok(client) => client,
            Err(_) => return Ok(false),
        }
    };
    let env = worker_env()?;
    let launch = Launch {
        id: id.to_owned(),
        name: None,
        cwd: std::env::current_dir().unwrap_or_default(),
        exe: std::env::current_exe().unwrap_or_default(),
        args: worker_args(std::env::args().skip(1), prompt),
        // The turn the screen left goes on in the worker.
        prompt: turn.then(|| super::jobs::CONTINUE.to_owned()),
        env,
        resume_from: Some(id.to_owned()),
    };
    client
        .call(super::protocol::JOB_SPAWN, json!(launch))
        .await
        .map(|_| true)
        .map_err(|error| error.to_string())
}

/// `/fork [prompt]`: a copy of the session `from` as of now starts in a worker of the daemon
/// under a new id, and the prompt reaches it as its first message. `from` goes on where it is.
///
/// # Errors
/// The daemon refuses the worker, or cannot be started.
pub async fn fork_off(
    paths: &DaemonPaths,
    from: &str,
    prompt: Option<&str>,
) -> Result<String, String> {
    let mut client = ensure(paths).await?;
    let id = crate::session::uuid();
    let env = worker_env()?;
    let launch = Launch {
        id: id.clone(),
        name: None,
        cwd: std::env::current_dir().unwrap_or_default(),
        exe: std::env::current_exe().unwrap_or_default(),
        args: worker_args(std::env::args().skip(1), None),
        prompt: prompt
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
        env,
        resume_from: Some(from.to_owned()),
    };
    client
        .call(super::protocol::JOB_SPAWN, json!(launch))
        .await
        .map(|_| id)
        .map_err(|error| error.to_string())
}

/// Stops the background session `id` that runs this process.
pub async fn stop_own(paths: &DaemonPaths, id: &str) {
    let _ = call(paths, super::protocol::JOB_STOP, json!({ "target": id })).await;
}

/// The id of the running background session that `from` names, if there is one.
async fn running_ids(client: &mut Client, from: &str) -> Option<String> {
    let list = client
        .call(super::protocol::JOB_LIST, Value::Null)
        .await
        .ok()?;
    list.as_array()?
        .iter()
        .filter(|card| card["kind"] == "background" && card["state"] != "exited")
        .filter_map(|card| card["id"].as_str())
        .find(|id| *id == from || (from.len() >= 8 && id.starts_with(from)))
        .map(str::to_owned)
}

/// What `tmrw --resume <id>` says of a session that runs in the background, if it does.
pub async fn running_in_background(paths: &DaemonPaths, id: &str) -> Option<String> {
    if std::env::var_os("TMRW_JOB_ID").is_some() {
        return None;
    }
    let mut client = Client::connect(paths.socket()).await.ok()?;
    let found = running_ids(&mut client, id).await?;
    let short = short(&found);
    Some(format!(
        "Session {short} is running in the background. Run tmrw attach {short} or tmrw stop {short} first to resume it here."
    ))
}

pub async fn logs(
    paths: &DaemonPaths,
    args: TargetArgs,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    match call(
        paths,
        super::protocol::JOB_LOGS,
        json!({ "target": args.target }),
    )
    .await
    {
        Ok(result) => {
            let _ = writeln!(out, "{}", result["text"].as_str().unwrap_or_default());
            0
        }
        Err(message) => fail(err, &message),
    }
}

pub async fn stop(
    paths: &DaemonPaths,
    args: TargetArgs,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    match call(
        paths,
        super::protocol::JOB_STOP,
        json!({ "target": args.target }),
    )
    .await
    {
        Ok(card) => {
            let _ = writeln!(
                out,
                "Stopped {} ({}). The conversation is saved: tmrw respawn {} or tmrw --resume {} continues it.",
                short(card["id"].as_str().unwrap_or_default()),
                card["name"].as_str().unwrap_or_default(),
                short(card["id"].as_str().unwrap_or_default()),
                card["id"].as_str().unwrap_or_default()
            );
            0
        }
        Err(message) => fail(err, &message),
    }
}

pub async fn remove(
    paths: &DaemonPaths,
    args: RmArgs,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let params = json!({
        "target": args.target,
        "discard_unpushed": args.discard_unpushed,
        "force_remove_worktree": args.force_remove_worktree,
    });
    match call(paths, super::protocol::JOB_RM, params).await {
        Ok(result) => {
            let id = short(result["id"].as_str().unwrap_or_default()).to_owned();
            match result["worktree"].as_str() {
                Some(path) => {
                    let _ = writeln!(
                        out,
                        "Removed {id} and its worktree {path}. The conversation stays in the journal."
                    );
                }
                None => {
                    let _ = writeln!(out, "Removed {id}. The conversation stays in the journal.");
                }
            }
            0
        }
        Err(message) => fail(err, &message),
    }
}

pub async fn respawn(
    paths: &DaemonPaths,
    args: RespawnArgs,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let params = json!({
        "target": args.target,
        "exe": std::env::current_exe().unwrap_or_default(),
    });
    match call(paths, super::protocol::JOB_RESPAWN, params).await {
        Ok(cards) => {
            for card in cards.as_array().into_iter().flatten() {
                let _ = writeln!(
                    out,
                    "Restarted {} ({}) on {}",
                    short(card["id"].as_str().unwrap_or_default()),
                    card["name"].as_str().unwrap_or_default(),
                    std::env::current_exe().unwrap_or_default().display()
                );
            }
            0
        }
        Err(message) => fail(err, &message),
    }
}

/// `tmrw agents`: the live sessions, from the daemon when it runs, else from the directory of
/// the sessions of the machine.
pub async fn agents(
    paths: &DaemonPaths,
    dirs: &tmrw_config::Dirs,
    args: AgentsArgs,
    out: &mut impl Write,
) -> i32 {
    if !args.json && std::io::stdout().is_terminal() {
        return super::agents_view::run(paths, dirs, args).await;
    }
    let cards = collect(paths, dirs, &args).await;
    if args.json {
        let _ = writeln!(out, "{}", script_cards(dirs, cards));
        return 0;
    }
    for card in &cards {
        let _ = writeln!(
            out,
            "{:<9}{:<12}{:<13}{:<20}{}",
            short(card["id"].as_str().unwrap_or_default()),
            card["kind"].as_str().unwrap_or_default(),
            card["state"].as_str().unwrap_or_default(),
            card["name"].as_str().unwrap_or_default(),
            card["cwd"].as_str().unwrap_or_default()
        );
    }
    0
}

/// The cards in the shape of `claude agents --json`, the daemon's own fields under `tomorrow`.
fn script_cards(dirs: &tmrw_config::Dirs, cards: Vec<Value>) -> Value {
    let journal = tmrw_store::Journal::open(dirs.journal()).ok();
    Value::Array(
        cards
            .into_iter()
            .map(|card| {
                let id = card["id"].as_str().unwrap_or_default().to_owned();
                let status = match card["state"].as_str().unwrap_or_default() {
                    "working" | "starting" => "working",
                    "waiting" => "waiting",
                    "idle" => "idle",
                    "exited" => "finished",
                    other => other,
                }
                .to_owned();
                let cost = journal
                    .as_ref()
                    .and_then(|journal| journal.sessions_cost(std::slice::from_ref(&id)).ok())
                    .map_or(0.0, |cost| cost.cost_micro_usd as f64 / 1e6);
                let branch = card["cwd"].as_str().and_then(|cwd| {
                    let out = std::process::Command::new("git")
                        .args(["-C", cwd, "rev-parse", "--abbrev-ref", "HEAD"])
                        .output()
                        .ok()?;
                    let name = String::from_utf8(out.stdout).ok()?.trim().to_owned();
                    (out.status.success() && !name.is_empty()).then_some(name)
                });
                json!({
                    "sessionId": id,
                    "name": card["name"],
                    "cwd": card["cwd"],
                    "pid": card["pid"],
                    "kind": card["kind"],
                    "status": status,
                    "costUsd": cost,
                    "gitBranch": branch,
                    "tomorrow": card,
                })
            })
            .collect(),
    )
}

/// The cards `agents` shows: those of the daemon, else the live sessions of the machine.
pub(super) async fn collect(
    paths: &DaemonPaths,
    dirs: &tmrw_config::Dirs,
    args: &AgentsArgs,
) -> Vec<Value> {
    let mut cards = match call(paths, super::protocol::JOB_LIST, Value::Null).await {
        Ok(Value::Array(cards)) => cards,
        _ if paths.host().is_some() => Vec::new(),
        _ => crate::peers::PeerHost::directory(dirs)
            .list()
            .into_iter()
            .map(|card| {
                json!({
                    "id": card.session_id().0,
                    "name": card.name(),
                    "cwd": card.cwd(),
                    "pid": card.pid(),
                    "kind": "interactive",
                    "state": match card.state() {
                        tmrw_core::PeerState::Busy => "working",
                        tmrw_core::PeerState::Idle => "idle",
                    },
                })
            })
            .collect(),
    };
    if !args.all && paths.host().is_none() {
        let root = args
            .cwd
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        cards.retain(|card| {
            card["cwd"]
                .as_str()
                .is_some_and(|cwd| Path::new(cwd).starts_with(&root))
        });
    }
    cards
}

fn fail(err: &mut impl Write, message: &str) -> i32 {
    let _ = writeln!(err, "{message}");
    1
}
