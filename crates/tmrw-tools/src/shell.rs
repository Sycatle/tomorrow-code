//! Bash commands that run in the background, and `TaskStop`, which ends them and the background
//! subagents.
//!
//! The command runs detached, in a process group of its own, and writes to a file the model
//! reads with `Read`. Claude Code 2.1.326 has no `BashOutput` or `TaskOutput` either: the output
//! file is the interface.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;
use tokio::process::Command;

use crate::output_cap::OutputCap;
use crate::task::{Background, CALLER, Finished, Halt, Hold};
use crate::{Tool, parse_input};

/// What the model asked for in `timeout` is capped here; without one, a command gets the default.
pub(crate) const DEFAULT_LIMIT: Duration = Duration::from_secs(30 * 60);
pub(crate) const MAX_LIMIT: Duration = Duration::from_secs(2 * 60 * 60);
/// A background command is reaped only once the session tree has been idle this long.
const IDLE_BEFORE_REAP: Duration = Duration::from_secs(30 * 60);
/// How often the memory is looked at.
const REAP_CHECK: Duration = Duration::from_secs(60);
/// Memory is critically low under this share of the total (one in twenty).
const CRITICAL_SHARE: u64 = 20;
/// Why a command reaped under memory pressure ended, as Claude Code says it.
pub(crate) const MEMORY_PRESSURE: &str = "stopped because the system is running low on memory";

/// The background commands of a session tree. Clones of the `Arc` share them; whatever still runs
/// when the last one is dropped is killed.
pub struct Shells {
    dir: PathBuf,
    next: AtomicUsize,
    running: Arc<Mutex<HashMap<String, Running>>>,
    /// Where an ended command is announced to the session that started it. Like `claude -p`, the
    /// run waits for its commands and tells the model when each one ends.
    background: Option<Arc<Background>>,
}

struct Running {
    pid: u32,
    command: String,
    /// Set by `TaskStop` or the memory pressure, so that the output file says who ended the
    /// command.
    stopped: Arc<Stop>,
    /// The session that started it.
    session: String,
    streams: Streams,
    /// Not a process: a call adopted by [`Shells::adopt_with`].
    adopted: bool,
}

/// Who ended a task from outside, if anyone did.
#[derive(Default)]
pub(crate) struct Stop(AtomicU8, tokio::sync::Notify);

impl Stop {
    const ASKED: u8 = 1;
    const MEMORY_PRESSURE: u8 = 2;

    /// `TaskStop`, `/clear`, the end of the session, or a person who stops every task.
    pub(crate) fn ask(&self) {
        self.0.store(Self::ASKED, Ordering::Relaxed);
        self.1.notify_one();
    }

    /// The system ran low on memory while the session was idle.
    fn reap(&self) {
        self.0.store(Self::MEMORY_PRESSURE, Ordering::Relaxed);
        self.1.notify_one();
    }

    /// Resolves once someone ended the task: what a task that is no process waits on.
    async fn wait(&self) {
        while !self.requested() {
            self.1.notified().await;
        }
    }

    pub(crate) fn requested(&self) -> bool {
        self.0.load(Ordering::Relaxed) != 0
    }

    fn reaped(&self) -> bool {
        self.0.load(Ordering::Relaxed) == Self::MEMORY_PRESSURE
    }
}

/// A command that was started: where its output goes.
pub struct Started {
    pub id: String,
    pub output: PathBuf,
}

/// Where the output of a spawned command goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Streams {
    /// Both streams to the output file: a background command.
    File,
    /// Both streams to the caller, which reads them from [`Spawned::child`] and writes the output
    /// file itself: a monitor.
    Piped,
}

/// A command [`Shells::spawn`] started, listed among the running tasks until dropped.
pub(crate) struct Spawned {
    pub(crate) id: String,
    pub(crate) output: PathBuf,
    pub(crate) child: tokio::process::Child,
    /// The process group of the command, which [`kill_group`] ends.
    pub(crate) pid: u32,
    /// Set by `TaskStop` or the memory pressure.
    pub(crate) stopped: Arc<Stop>,
    /// The session the command reports to, when the shells announce their commands.
    pub(crate) announce: Option<Announce>,
    pub(crate) listed: Listed,
}

/// The session a background task reports to, which waits on the task until this is dropped.
pub(crate) struct Announce {
    background: Arc<Background>,
    session: String,
    hold: Hold,
    /// Ends the task when a person stops them all.
    halt: Halt,
}

impl Announce {
    /// Resolves once a person stopped every task of the tree, this one included.
    pub(crate) async fn halted(&self) {
        self.halt.halted().await;
    }

    /// Whether a person stopped every task since this one started.
    pub(crate) fn was_halted(&self) -> bool {
        self.halt.is_halted()
    }

    /// Tells the session of an event while the task runs on.
    pub(crate) fn post(&self, report: Finished) {
        self.background.post(&self.session, report);
    }

    /// The task ended with `report`.
    pub(crate) fn finish(self, report: Finished) {
        self.post(report);
    }
}

impl Drop for Announce {
    fn drop(&mut self) {
        self.background.release(&self.session, self.hold);
    }
}

/// Removes its task from the running ones when dropped.
pub(crate) struct Listed {
    running: Arc<Mutex<HashMap<String, Running>>>,
    id: String,
}

impl Drop for Listed {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.id);
    }
}

/// Tells the end of an adopted task: its id, label, outcome and output file.
type Tell = Box<dyn FnOnce(String, String, Result<String, String>, &Path) -> Finished + Send>;

impl Shells {
    /// `dir` receives one `<id>.output` file per command.
    pub fn new(dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            dir,
            next: AtomicUsize::new(1),
            running: Arc::default(),
            background: None,
        })
    }

    /// Commands announce their end in `background`, under the session of the tool call.
    pub fn announced(dir: PathBuf, background: Arc<Background>) -> Arc<Self> {
        Arc::new(Self {
            dir,
            next: AtomicUsize::new(1),
            running: Arc::default(),
            background: Some(background),
        })
    }

    /// Starts `command` detached, in a process group of its own, with a new output file, which
    /// receives both its streams unless they are [`Streams::Piped`]. It is listed among the
    /// running tasks, which `TaskStop` ends, until the [`Spawned`] is dropped.
    pub(crate) fn spawn(
        &self,
        mut command: Command,
        label: &str,
        streams: Streams,
    ) -> Result<Spawned, String> {
        let id = format!("b{}", self.next.fetch_add(1, Ordering::Relaxed));
        let output = self.dir.join(format!("{id}.output"));
        let child = create_output(&self.dir, &output)
            .map_err(|err| format!("Cannot create the output file {}: {err}", output.display()))
            .and_then(|file| {
                let (out, err) = match streams {
                    Streams::File => {
                        let again = file.try_clone().map_err(|err| {
                            format!("Cannot open the output file {}: {err}", output.display())
                        })?;
                        (Stdio::from(file), Stdio::from(again))
                    }
                    Streams::Piped => (Stdio::piped(), Stdio::piped()),
                };
                command
                    .stdin(Stdio::null())
                    .stdout(out)
                    .stderr(err)
                    .kill_on_drop(true)
                    .process_group(0)
                    .spawn()
                    .map_err(|err| format!("Failed to start bash: {err}"))
            })?;
        let pid = child.id().unwrap_or_default();
        let stopped = Arc::new(Stop::default());
        let session = CALLER
            .try_with(|caller| caller.session.to_string())
            .unwrap_or_default();
        self.lock().insert(
            id.clone(),
            Running {
                pid,
                command: label.to_string(),
                stopped: stopped.clone(),
                session: session.clone(),
                streams,
                adopted: false,
            },
        );
        let hold = match streams {
            Streams::File => Hold::Task,
            Streams::Piped => Hold::Monitor,
        };
        let announce = self.background.clone().map(|background| {
            background.hold(&session, hold);
            Announce {
                halt: background.halt(),
                background,
                session,
                hold,
            }
        });
        Ok(Spawned {
            listed: Listed {
                running: self.running.clone(),
                id: id.clone(),
            },
            id,
            output,
            child,
            pid,
            stopped,
            announce,
        })
    }

    /// Runs `command` detached, with both output streams in a file. `after` runs once the command
    /// is over and may return a note for the end of that file (what the sandbox refused).
    pub fn start(
        &self,
        command: Command,
        label: &str,
        limit: Duration,
        after: impl FnOnce() -> Option<String> + Send + 'static,
    ) -> Result<Started, String> {
        let spawned = match self.spawn(command, label, Streams::File) {
            Ok(spawned) => spawned,
            Err(error) => {
                after();
                return Err(error);
            }
        };
        let started = Started {
            id: spawned.id.clone(),
            output: spawned.output.clone(),
        };
        let cap = OutputCap::default();
        let label = label.to_string();
        tokio::spawn(async move {
            let Spawned {
                id,
                output: path,
                mut child,
                pid,
                stopped,
                announce,
                listed,
            } = spawned;
            let halted = async {
                match &announce {
                    Some(announce) => announce.halted().await,
                    None => std::future::pending().await,
                }
            };
            let status = tokio::select! {
                status = child.wait() => Ok(status),
                // A person stopped every task: told as a `TaskStop`, without starting a turn.
                () = halted => {
                    stopped.ask();
                    kill_group(pid);
                    Ok(child.wait().await)
                }
                () = tokio::time::sleep(limit) => {
                    kill_group(pid);
                    let _ = child.wait().await;
                    Err(format!(
                        "[Command stopped after reaching its background time limit of {} s]",
                        limit.as_secs()
                    ))
                }
                () = cap.exceeded(&path) => {
                    kill_group(pid);
                    let _ = child.wait().await;
                    Err(cap.cut(&path).await)
                }
            };
            if stopped.reaped() {
                let note = after().map(|note| format!("\n{note}")).unwrap_or_default();
                append(&path, &format!("{note}\n[Command {MEMORY_PRESSURE}]\n"));
                drop(listed);
                if let Some(announce) = announce {
                    announce.finish(Finished::reaped(id, label, &path));
                }
                return;
            }
            let (end, success) = match status {
                Err(end) => (end, false),
                Ok(_) if stopped.requested() => ("[Command stopped]".into(), false),
                Ok(Ok(status)) => match status.code() {
                    Some(code) => (format!("[Command exited with code {code}]"), code == 0),
                    None => ("[Command terminated by a signal]".into(), false),
                },
                Ok(Err(err)) => (format!("[Command could not be waited for: {err}]"), false),
            };
            let note = after().map(|note| format!("\n{note}")).unwrap_or_default();
            append(&path, &format!("{note}\n{end}\n"));
            drop(listed);
            if let Some(announce) = announce {
                let outcome = if success { Ok(end) } else { Err(end) };
                let finished = Finished::command(id, label, outcome, &path);
                let finished = match announce.was_halted() {
                    true => finished.quiet(),
                    false => finished,
                };
                announce.finish(finished);
            }
        });
        Ok(started)
    }

    /// Runs `work`, which is no process (an MCP call the server runs as a task), in the
    /// background as a command runs: listed among the tasks, its result written to a new output
    /// file and announced to the session that started it. `TaskStop`, the memory pressure or a
    /// person who stops every task drops `work` and calls `stop`.
    pub fn adopt(
        &self,
        label: &str,
        work: BoxFuture<'static, Result<String, String>>,
        stop: Box<dyn FnOnce() + Send>,
    ) -> Result<Started, String> {
        self.adopt_with(label, work, stop, Box::new(Finished::call))
    }

    /// [`Self::adopt`], the end told by `tell` (a `REPL` script tells its own event).
    pub(crate) fn adopt_with(
        &self,
        label: &str,
        work: BoxFuture<'static, Result<String, String>>,
        stop: Box<dyn FnOnce() + Send>,
        tell: Tell,
    ) -> Result<Started, String> {
        let id = format!("b{}", self.next.fetch_add(1, Ordering::Relaxed));
        let output = self.dir.join(format!("{id}.output"));
        create_output(&self.dir, &output)
            .map_err(|err| format!("Cannot create the output file {}: {err}", output.display()))?;
        let stopped = Arc::new(Stop::default());
        let session = CALLER
            .try_with(|caller| caller.session.to_string())
            .unwrap_or_default();
        self.lock().insert(
            id.clone(),
            Running {
                pid: 0,
                command: label.to_string(),
                stopped: stopped.clone(),
                session: session.clone(),
                streams: Streams::File,
                adopted: true,
            },
        );
        let announce = self.background.clone().map(|background| {
            background.hold(&session, Hold::Task);
            Announce {
                halt: background.halt(),
                background,
                session,
                hold: Hold::Task,
            }
        });
        let listed = Listed {
            running: self.running.clone(),
            id: id.clone(),
        };
        let started = Started {
            id: id.clone(),
            output: output.clone(),
        };
        let label = label.to_string();
        tokio::spawn(async move {
            let halted = async {
                match &announce {
                    Some(announce) => announce.halted().await,
                    None => std::future::pending().await,
                }
            };
            let outcome = tokio::select! {
                outcome = work => outcome,
                () = stopped.wait() => {
                    stop();
                    Err("[Call stopped]".into())
                }
                () = halted => {
                    stopped.ask();
                    stop();
                    Err("[Call stopped]".into())
                }
            };
            let text = match &outcome {
                Ok(text) | Err(text) => text,
            };
            append(&output, &format!("{text}\n"));
            drop(listed);
            if let Some(announce) = announce {
                let finished = tell(id, label, outcome, &output);
                let finished = match announce.was_halted() {
                    true => finished.quiet(),
                    false => finished,
                };
                announce.finish(finished);
            }
        });
        Ok(started)
    }

    /// Kills the command and its children; the error lists what runs.
    pub fn stop(&self, id: &str) -> Result<String, String> {
        let running = self.lock();
        let Some(task) = running.get(id) else {
            drop(running);
            return Err(not_found(id, self.ids()));
        };
        task.stopped.ask();
        kill_group(task.pid);
        Ok(format!(
            "Successfully stopped task: {id} ({})",
            task.command
        ))
    }

    /// The commands and monitors that run, by ID.
    fn ids(&self) -> Vec<String> {
        let mut ids = self.lock().keys().cloned().collect::<Vec<_>>();
        ids.sort();
        ids
    }

    /// Stops the monitors `session` started: a session that the person left (`/clear`) is told
    /// of nothing more. Its background commands run on, their output in their files.
    pub fn stop_monitors(&self, session: &str) {
        for task in self.lock().values() {
            if task.session == session && task.streams == Streams::Piped {
                task.stopped.ask();
                kill_group(task.pid);
            }
        }
    }

    /// Kills every command that still runs: the end of a `-p` session.
    pub fn kill_all(&self) {
        for task in self.lock().values() {
            task.stopped.ask();
            kill_group(task.pid);
        }
    }

    /// Kills the background commands, as Claude Code does, when the system is critically low on
    /// memory and the session tree has been idle for 30 minutes, with no turn and no subagent
    /// running; until the shells are dropped. Monitors run on.
    pub fn reap_under_pressure(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let shells = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(REAP_CHECK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let Some(shells) = shells.upgrade() else {
                    return;
                };
                shells.reap_if_idle(IDLE_BEFORE_REAP, memory_critical);
            }
        })
    }

    /// Reaps once the tree has been idle for `idle` and `critical` says memory is short; it is
    /// asked only then, and when a command runs in the background. Returns how many.
    fn reap_if_idle(&self, idle: Duration, critical: impl FnOnce() -> bool) -> usize {
        let Some(background) = &self.background else {
            return 0;
        };
        if background.idle_for().is_none_or(|rested| rested < idle)
            || !self
                .lock()
                .values()
                .any(|task| task.streams == Streams::File)
            || !critical()
        {
            return 0;
        }
        self.reap()
    }

    /// Kills the commands that run in the background, not the monitors. Each one tells its
    /// session why. Returns how many.
    fn reap(&self) -> usize {
        let running = self.lock();
        let reaped = running
            .values()
            .filter(|task| task.streams == Streams::File && !task.stopped.requested());
        let mut count = 0;
        for task in reaped {
            task.stopped.reap();
            kill_group(task.pid);
            count += 1;
        }
        count
    }

    /// The commands and monitors that run, as Claude Code's `background_tasks` of `Stop` lists
    /// them.
    pub fn in_flight(&self) -> Vec<Value> {
        let mut tasks = self
            .lock()
            .iter()
            .map(|(id, task)| {
                let command = clip(&task.command);
                if task.adopted {
                    return json!({
                        "id": id,
                        "type": "mcp_tool",
                        "status": "running",
                        "description": command,
                    });
                }
                match task.streams {
                    Streams::File => json!({
                        "id": id,
                        "type": "shell",
                        "status": "running",
                        "description": command,
                        "command": command,
                    }),
                    Streams::Piped => json!({
                        "id": id,
                        "type": "monitor",
                        "status": "running",
                        "description": command,
                    }),
                }
            })
            .collect::<Vec<_>>();
        tasks.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        tasks
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Running>> {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// `text` cut at 1,000 characters, as Claude Code cuts the fields of `background_tasks`: the
/// cut ends with `… [+N chars]`.
pub(crate) fn clip(text: &str) -> String {
    const MAX: usize = 1_000;
    let over = text.chars().count().saturating_sub(MAX);
    match over {
        0 => text.to_owned(),
        _ => format!(
            "{}\u{2026} [+{over} chars]",
            text.chars().take(MAX).collect::<String>()
        ),
    }
}

impl Drop for Shells {
    fn drop(&mut self) {
        self.kill_all();
    }
}

/// The command is its own process group leader, so the group reaches what it spawned. One
/// syscall: it does not block the runtime.
pub(crate) fn kill_group(pid: u32) {
    let Ok(pid) = i32::try_from(pid) else { return };
    if pid > 0 {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
}

/// Whether the system is critically low on memory: on Linux, less than one twentieth of it
/// available. Never elsewhere.
fn memory_critical() -> bool {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .is_some_and(|info| critical_in(&info))
}

/// What `TaskStop` answers when nothing that runs has the ID `id`.
fn not_found(id: &str, running: Vec<String>) -> String {
    match running.is_empty() {
        true => format!("No running background task with ID: {id}. Nothing runs."),
        false => format!(
            "No running background task with ID: {id}. Running: {}.",
            running.join(", ")
        ),
    }
}

/// Reads `MemTotal` and `MemAvailable` in `/proc/meminfo`.
fn critical_in(meminfo: &str) -> bool {
    let field = |name: &str| {
        meminfo.lines().find_map(|line| {
            line.strip_prefix(name)?
                .trim()
                .strip_suffix("kB")?
                .trim()
                .parse::<u64>()
                .ok()
        })
    };
    match (field("MemTotal:"), field("MemAvailable:")) {
        (Some(total), Some(available)) => available.saturating_mul(CRITICAL_SHARE) < total,
        _ => false,
    }
}

fn create_output(dir: &Path, path: &Path) -> std::io::Result<std::fs::File> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    // The output may contain secrets that the command printed.
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

fn append(path: &Path, text: &str) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = file.write_all(text.as_bytes());
    }
}

/// Ends a background command, monitor or subagent.
pub struct TaskStop {
    shells: Arc<Shells>,
    /// Where the background subagents run, when the session launches any.
    agents: Option<Arc<Background>>,
}

impl TaskStop {
    pub fn new(shells: Arc<Shells>) -> Self {
        Self {
            shells,
            agents: None,
        }
    }

    /// Stops the background subagents of `background` as well, by agent ID or by name.
    pub fn with_agents(mut self, background: Arc<Background>) -> Self {
        self.agents = Some(background);
        self
    }

    /// Stops the task `id`: a background command, a monitor or a subagent.
    ///
    /// # Errors
    /// No task runs under `id`: the message lists those that run.
    pub fn stop(&self, id: &str) -> Result<String, String> {
        let Some(agents) = &self.agents else {
            return self.shells.stop(id);
        };
        if let Some(stopped) = agents.stop_agent(id) {
            return stopped;
        }
        self.shells.stop(id).map_err(|_| {
            let mut running = self.shells.ids();
            running.extend(agents.agents());
            not_found(id, running)
        })
    }
}

#[derive(Deserialize)]
struct Input {
    task_id: Option<String>,
    /// The name Claude Code used before `TaskStop`.
    shell_id: Option<String>,
}

impl Tool for TaskStop {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "TaskStop".into(),
            description: "\n- Stops a running background task by its ID\n- Takes a task_id \
                parameter identifying the task to stop\n- To stop an agent-team teammate, pass \
                its agent ID or bare teammate name as task_id\n- To stop a background agent \
                spawned with a name, pass that name as task_id\n- Returns a success or failure \
                status\n- Use this tool when you need to terminate a long-running task\n"
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "The ID of the background task to stop. Agent-team \
                            teammates and named background agents are also accepted by agent ID \
                            or name."
                    },
                    "shell_id": {
                        "type": "string",
                        "description": "Deprecated: use task_id instead"
                    }
                },
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("TaskStop", input)?;
            let id = input
                .task_id
                .or(input.shell_id)
                .ok_or("Missing required parameter: task_id")?;
            self.stop(&id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::Caller;

    fn bash(script: &str) -> Command {
        let mut command = Command::new("bash");
        command.arg("-c").arg(script);
        command
    }

    async fn output_of(started: &Started, until: &str) -> String {
        for _ in 0..200 {
            let text = std::fs::read_to_string(&started.output).unwrap_or_default();
            if text.contains(until) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "no {until:?} in {:?}",
            std::fs::read_to_string(&started.output)
        );
    }

    #[tokio::test]
    async fn a_command_writes_its_output_and_its_exit_code_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let shells = Shells::new(dir.path().join("tasks"));

        let started = shells
            .start(
                bash("echo out; echo err >&2; exit 3"),
                "demo",
                DEFAULT_LIMIT,
                || Some("note".into()),
            )
            .unwrap();

        let text = output_of(&started, "[Command exited").await;
        assert_eq!(started.id, "b1");
        assert!(text.starts_with("out\nerr\n"), "{text}");
        assert!(text.contains("note"), "{text}");
        assert!(text.contains("[Command exited with code 3]"), "{text}");
        assert!(shells.stop("b1").is_err());
    }

    #[tokio::test]
    async fn an_idle_session_short_of_memory_has_its_background_commands_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let background = Background::new();
        let shells = Shells::announced(dir.path().join("tasks"), background.clone());
        let working = background.working();
        let started = shells
            .start(bash("sleep 30"), "sleep 30", DEFAULT_LIMIT, || None)
            .unwrap();

        assert_eq!(shells.reap_if_idle(Duration::ZERO, || true), 0, "at work");
        drop(working);
        assert_eq!(
            shells.reap_if_idle(IDLE_BEFORE_REAP, || true),
            0,
            "not idle long enough"
        );
        assert_eq!(shells.reap_if_idle(Duration::ZERO, || false), 0, "memory");
        assert_eq!(shells.reap_if_idle(Duration::ZERO, || true), 1);

        let finished = background.wait("", true).await;
        let notification = finished[0].notification();
        for part in [
            "<status>killed</status>",
            "<summary>Background command \"sleep 30\" was stopped because the system is running \
             low on memory</summary>\n<note>This is not a failure of the command.",
        ] {
            assert!(notification.contains(part), "{notification}");
        }
        let output = std::fs::read_to_string(&started.output).unwrap();
        assert!(
            output.ends_with("[Command stopped because the system is running low on memory]\n"),
            "{output}"
        );
        assert_eq!(shells.reap_if_idle(Duration::ZERO, || true), 0, "none left");
    }

    #[test]
    fn memory_is_critical_under_a_twentieth_available() {
        let info = |available: u64| {
            format!("MemTotal:       16000000 kB\nMemFree: 1 kB\nMemAvailable:   {available} kB\n")
        };
        assert!(critical_in(&info(700_000)));
        assert!(!critical_in(&info(900_000)));
        assert!(!critical_in("MemTotal: 1 kB\n"), "unreadable");
    }

    #[tokio::test]
    async fn an_announced_command_is_waited_for_and_notified_to_its_session() {
        let dir = tempfile::tempdir().unwrap();
        let background = Background::new();
        let shells = Shells::announced(dir.path().join("tasks"), background.clone());
        let caller = Caller {
            session: "s".into(),
            ..Caller::default()
        };

        let started = CALLER
            .scope(caller, async {
                shells.start(bash("sleep 0.2; exit 4"), "nap", DEFAULT_LIMIT, || None)
            })
            .await
            .unwrap();
        let finished = background.wait("s", true).await;

        assert_eq!(finished.len(), 1);
        assert_eq!(
            finished[0].outcome,
            Err("[Command exited with code 4]".into())
        );
        let notification = finished[0].notification();
        assert!(
            notification.contains("<task-id>b1</task-id>"),
            "{notification}"
        );
        assert!(
            notification.contains(&started.output.display().to_string()),
            "{notification}"
        );
        assert!(
            notification.contains("<status>failed</status>"),
            "{notification}"
        );
        assert!(
            background.wait("s", true).await.is_empty(),
            "nothing left to wait for"
        );
    }

    #[tokio::test]
    async fn a_person_who_stops_every_task_ends_the_commands_without_waking_their_session() {
        let dir = tempfile::tempdir().unwrap();
        let background = Background::new();
        background.wake_between_turns();
        let shells = Shells::announced(dir.path().join("tasks"), background.clone());
        let caller = Caller {
            session: "s".into(),
            ..Caller::default()
        };
        let started = CALLER
            .scope(caller, async {
                shells.start(bash("sleep 30"), "nap", DEFAULT_LIMIT, || None)
            })
            .await
            .unwrap();
        assert_eq!(background.running("s"), 1);

        assert_eq!(background.stop_all(), 1);

        output_of(&started, "[Command stopped]").await;
        let posted = tokio::time::timeout(Duration::from_millis(200), background.posted("s"));
        assert!(posted.await.is_err(), "a stopped command starts no turn");
        let finished = background.wait("s", true).await;
        assert_eq!(finished[0].outcome, Err("[Command stopped]".into()));
        assert_eq!(background.running("s"), 0);
    }

    #[tokio::test]
    async fn stop_kills_the_command_and_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("alive");
        let shells = Shells::new(dir.path().join("tasks"));
        let script = format!(
            "(while true; do touch {m}; sleep 0.05; done) & wait",
            m = marker.display()
        );
        let started = shells
            .start(bash(&script), "loop", DEFAULT_LIMIT, || None)
            .unwrap();
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let message = shells.stop(&started.id).unwrap();

        assert!(message.contains("loop"), "{message}");
        output_of(&started, "[Command stopped]").await;
        std::fs::remove_file(&marker).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!marker.exists(), "a child outlived the stop");
    }

    #[tokio::test]
    async fn kill_all_ends_every_command_and_a_limit_ends_a_slow_one() {
        let dir = tempfile::tempdir().unwrap();
        let shells = Shells::new(dir.path().join("tasks"));
        let slow = shells
            .start(bash("sleep 30"), "slow", Duration::from_millis(100), || {
                None
            })
            .unwrap();
        let other = shells
            .start(bash("sleep 30"), "other", DEFAULT_LIMIT, || None)
            .unwrap();

        output_of(&slow, "time limit").await;
        shells.kill_all();

        output_of(&other, "[Command stopped]").await;
    }

    #[tokio::test]
    async fn the_tool_names_the_running_tasks_when_the_id_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let shells = Shells::new(dir.path().join("tasks"));
        let started = shells
            .start(bash("sleep 30"), "sleeper", DEFAULT_LIMIT, || None)
            .unwrap();
        let tool = TaskStop::new(shells.clone());

        let error = tool.call(json!({ "task_id": "b9" })).await.unwrap_err();
        let ok = tool.call(json!({ "shell_id": started.id })).await.unwrap();

        assert!(error.contains("Running: b1"), "{error}");
        assert!(ok.contains("sleeper"), "{ok}");
        assert!(tool.call(json!({})).await.unwrap_err().contains("task_id"));
    }
}
