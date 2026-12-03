//! `Monitor`: a script that runs in the background, each line of its stdout an event told to the
//! session that started it, as Claude Code 2.1.330 does.
//!
//! The script runs as a background Bash command does: the session's directory, the same sandbox,
//! a task `TaskStop` ends. Lines that come within 200 ms of each other make one event; a script
//! that prints faster than the session can read is held back, then stopped.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;

use crate::bash::Bash;
use crate::shell::{Announce, Shells, Spawned, Streams, kill_group};
use crate::task::{CALLER, Finished, SYSTEM_NOTIFICATION, escape_xml};
use crate::{Tool, parse_input};

const DEFAULT_TIMEOUT_MS: u64 = 300_000;
const MIN_TIMEOUT_MS: u64 = 1_000;
/// A deadline above this is capped to it.
const MAX_TIMEOUT_MS: u64 = 600_000;
/// Lines that come within this of the first one go in the same event.
const BATCH: Duration = Duration::from_millis(200);
/// The characters of a line, and of an event, past which the rest is cut.
const LINE_CHARS: usize = 500;
const EVENT_CHARS: usize = 3_000;
/// How long the pipe is read after the script exited.
const DRAIN: Duration = Duration::from_millis(100);
/// What a monitor's output file may weigh: Claude Code's cap on a tool result on disk.
const FILE_BYTES: u64 = 1 << 30;
/// The most of a line without its end that is kept.
const PARTIAL_BYTES: usize = 1024 * 1024;
/// Events in a burst, and how often one more is allowed.
const BURST: u32 = 10;
const REFILL: Duration = Duration::from_secs(2);
/// A script held back this long without a pause is stopped.
const FLOODING: Duration = Duration::from_secs(30);

/// Claude Code's description, without its last part on the `ws` source, which tmrw does not have.
const DESCRIPTION: &str = "Start a background monitor that streams events from a long-running script. Each stdout line is an event \u{2014} you keep working and notifications arrive in the chat. Events arrive on their own schedule and are not replies from the user, even if one lands while you're waiting for the user to answer a question.

Pick by how many notifications you need:
- **One** (\"tell me when the server is ready / the build finishes\") \u{2192} use **Bash with `run_in_background`** and a command that exits when the condition is true, e.g. `until grep -q \"Ready in\" dev.log; do sleep 0.5; done`. You get a single completion notification when it exits.
- **One per occurrence, until the monitor expires (re-arm to continue)** (\"tell me every time an ERROR line appears\") \u{2192} Monitor with an unbounded command (`tail -f`, `inotifywait -m`, `while true`).
- **One per occurrence, until a known end** (\"emit each CI step result, stop when the run completes\") \u{2192} Monitor with a command that emits lines and then exits.

Your script's stdout is the event stream. Each line becomes a notification. Exit ends the watch.

  # Each matching log line is an event
  tail -f /var/log/app.log | grep --line-buffered \"ERROR\"

  # Each file change is an event
  inotifywait -m -q --format '%e %f' /watched/dir

  # Poll GitHub for new PR comments and emit one line per new comment
  last=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  while true; do
    now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
    gh api \"repos/owner/repo/issues/123/comments?since=$last\" --jq '.[] | \"\\(.user.login): \\(.body)\"'
    last=$now; sleep 30
  done

  # Node script that emits events as they arrive (e.g. WebSocket listener)
  node watch-for-events.js

  # Per-occurrence with a natural end: emit each CI check as it lands, exit when the run completes
  prev=\"\"
  while true; do
    s=$(gh pr checks 123 --json name,bucket)
    cur=$(jq -r '.[] | select(.bucket!=\"pending\") | \"\\(.name): \\(.bucket)\"' <<<\"$s\" | sort)
    comm -13 <(echo \"$prev\") <(echo \"$cur\")
    prev=$cur
    jq -e 'all(.bucket!=\"pending\")' <<<\"$s\" >/dev/null && break
    sleep 30
  done

**Don't use an unbounded command for a single notification.** `tail -f`, `inotifywait -m`, and `while true` never exit on their own, so the monitor stays armed until timeout even after the event has fired. For \"tell me when X is ready,\" use Bash `run_in_background` with an `until` loop instead (one notification, ends in seconds). Note that `tail -f log | grep -m 1 ...` does *not* fix this: if the log goes quiet after the match, `tail` never receives SIGPIPE and the pipeline hangs anyway.

**Script quality:**
- Every pipe stage must flush per line or matches sit in its buffer unseen: `grep` needs `--line-buffered`, `awk` needs `fflush()`. `head` cannot flush at all \u{2014} `| head -N` delivers nothing until N matches accumulate, then ends the stream.
- In poll loops, handle transient failures (`curl ... || true`) \u{2014} one failed request shouldn't kill the monitor.
- Poll intervals: 30s+ for remote APIs (rate limits), 0.5-1s for local checks.
- Write a specific `description` \u{2014} it appears in every notification (\"errors in deploy.log\" not \"watching logs\").
- Only stdout is the event stream. Stderr goes to the output file (readable via Read) but does not trigger notifications \u{2014} for a command you run directly (e.g. `python train.py 2>&1 | grep --line-buffered ...`), merge stderr with `2>&1` so its failures reach your filter. (No effect on `tail -f` of an existing log \u{2014} that file only contains what its writer redirected.)

**Coverage \u{2014} silence is not success.** When watching a job or process for an outcome, your filter must match every terminal state, not just the happy path. A monitor that greps only for the success marker stays silent through a crashloop, a hung process, or an unexpected exit \u{2014} and silence looks identical to \"still running.\" Before arming, ask: *if this process crashed right now, would my filter emit anything?* If not, widen it.

  # Wrong \u{2014} silent on crash, hang, or any non-success exit
  tail -f run.log | grep --line-buffered \"elapsed_steps=\"

  # Right \u{2014} one alternation covering progress + the failure signatures you'd act on
  tail -f run.log | grep -E --line-buffered \"elapsed_steps=|Traceback|Error|FAILED|assert|Killed|OOM\"

For poll loops checking job state, emit on every terminal status (`succeeded|failed|cancelled|timeout`), not just success. If you cannot confidently enumerate the failure signatures, broaden the grep alternation rather than narrow it \u{2014} some extra noise is better than missing a crashloop.

**Output volume**: Every stdout line is a conversation message, so the filter should be selective \u{2014} but selective means \"the lines you'd act on,\" not \"only good news.\" Never pipe raw logs; filter to exactly the success and failure signals you care about. Monitors that produce too many events are automatically stopped; restart with a tighter filter if this happens.

Stdout lines within 200ms are batched into a single notification, so multiline output from a single event groups naturally.

The script runs in the same shell environment as Bash. Exit ends the watch (exit code is reported). Every monitor expires after `timeout_ms` (default 5 minutes, at most 10 minutes): it is killed and you get one notice with the event count. Re-arm it if you still need the watch; for a long watch (PR monitoring, log tails) set `timeout_ms` to the maximum and re-arm on each expiry, and widen the filter if an expiry with no events was unexpected. Use TaskStop to cancel early.";

/// Starts monitors in the session's shells.
pub struct Monitor {
    bash: Bash,
    shells: Arc<Shells>,
}

impl Monitor {
    /// The scripts run as `bash` runs its commands; `shells` must announce them to the sessions.
    pub fn new(bash: Bash, shells: Arc<Shells>) -> Self {
        Self { bash, shells }
    }
}

/// The script always runs in the sandbox when there is one: no field takes it out.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    description: String,
    timeout_ms: Option<f64>,
    command: Option<String>,
    #[serde(default)]
    allowed_domains: Vec<String>,
}

impl Tool for Monitor {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Monitor".into(),
            description: DESCRIPTION.into(),
            input_schema: json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "description": {
                        "description": "Short human-readable description of what you are monitoring (shown in notifications).",
                        "type": "string"
                    },
                    "timeout_ms": {
                        "description": "Kill the monitor after this deadline. Default 300000ms. Deadlines above 600000ms are capped to 600000ms. You are notified at expiry and can re-arm.",
                        "default": 300000,
                        "type": "number",
                        "minimum": 1000,
                        "maximum": 3600000
                    },
                    "command": {
                        "description": "Shell command or script. Each stdout line is an event; exit ends the watch.",
                        "type": "string"
                    },
                    "allowed_domains": crate::bash::allowed_domains_property()
                },
                "required": ["description", "timeout_ms"],
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Monitor", input)?;
            let command = input
                .command
                .filter(|command| !command.trim().is_empty())
                .ok_or("Monitor needs a command: its stdout lines are the events")?;
            let timeout = timeout(input.timeout_ms);
            let (process, run) = self.bash.watcher(&command, input.allowed_domains).await?;
            let spawned = self.shells.spawn(process, &command, Streams::Piped)?;
            let tool_use = CALLER
                .try_with(|caller| caller.call.to_string())
                .unwrap_or_default();
            let id = spawned.id.clone();
            let watch = Watch {
                description: input.description,
                tool_use,
                timeout,
            };
            tokio::spawn(async move {
                watch.run(spawned).await;
                drop(run.finish());
            });
            Ok(format!(
                "Monitor started (task {id}, expires in {} unless the source ends first; you get \
                 one notice at expiry \u{2014} re-arm if you still need the watch). You will be \
                 notified on each event. Keep working \u{2014} do not poll or sleep. Events may \
                 arrive while you are waiting for the user \u{2014} an event is not their reply.",
                duration(timeout)
            ))
        })
    }
}

/// The deadline the model asked for, within Claude Code's bounds.
fn timeout(asked: Option<f64>) -> Duration {
    let ms = asked
        .filter(|ms| ms.is_finite())
        .map_or(DEFAULT_TIMEOUT_MS, |ms| ms.max(0.0) as u64);
    Duration::from_millis(ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS))
}

/// `2s`, `1m`, `1m 30s`, as Claude Code writes a duration.
fn duration(span: Duration) -> String {
    let seconds = (span.as_millis() as f64 / 1000.0).round() as u64;
    match (seconds / 60, seconds % 60) {
        (0, seconds) => format!("{seconds}s"),
        (minutes, 0) => format!("{minutes}m"),
        (minutes, seconds) => format!("{minutes}m {seconds}s"),
    }
}

/// One monitor while it runs: what it watches, for whom, and until when.
struct Watch {
    description: String,
    /// The call that started it, named in its end.
    tool_use: String,
    timeout: Duration,
}

/// How a watch ended.
enum End {
    /// The script exited, with its code, or `None` for a signal.
    Exited(Option<i32>),
    /// The deadline came first.
    Expired,
    /// The script printed more than the session can read, for too long.
    Flooded { suppressed: u32, over: Duration },
    /// `TaskStop`.
    Stopped,
}

impl Watch {
    async fn run(self, spawned: Spawned) {
        let Spawned {
            id,
            output,
            mut child,
            pid,
            stopped,
            announce,
            listed,
        } = spawned;
        let Some(announce) = announce else {
            kill_group(pid);
            return;
        };
        let file = OutputFile::open(&output);
        let mut stdout = child.stdout.take();
        let stderr = child
            .stderr
            .take()
            .map(|pipe| tokio::spawn(file.clone().stderr(pipe)));
        let deadline = Instant::now() + self.timeout;
        let mut batch = Batch::default();
        let mut limit = Limit::new(Instant::now());
        let mut flush_at: Option<Instant> = None;
        let mut chunk = vec![0u8; 8192];
        // The exit code, once the script exited; what it printed before is still in the pipe for
        // a moment, unless something it left running holds the pipe open.
        let mut exited: Option<Option<i32>> = None;
        let mut grace: Option<Instant> = None;
        let end = loop {
            tokio::select! {
                read = read(&mut stdout, &mut chunk) => match read {
                    Some(bytes) => {
                        file.write(&chunk[..bytes]);
                        batch.push(&chunk[..bytes]);
                        if flush_at.is_none() && batch.has_lines() {
                            flush_at = Some(Instant::now() + BATCH);
                        }
                    }
                    None => stdout = None,
                },
                () = sleep_until(flush_at) => {
                    flush_at = None;
                    if let Some(text) = batch.take(false)
                        && let Some(end) = self.deliver(&announce, &id, &mut limit, text)
                    {
                        break end;
                    }
                }
                status = child.wait(), if exited.is_none() => {
                    exited = Some(status.ok().and_then(|status| status.code()));
                    grace = Some(Instant::now() + DRAIN);
                }
                () = sleep_until(grace) => break End::Exited(exited.flatten()),
                () = tokio::time::sleep_until(deadline) => break End::Expired,
                // A person stopped every task: the watch ends as on `TaskStop`, untold.
                () = announce.halted() => {
                    stopped.ask();
                    break End::Stopped;
                }
            }
            if stdout.is_none()
                && let Some(code) = exited
            {
                break End::Exited(code);
            }
        };
        let end = match end {
            End::Exited(_) | End::Expired if stopped.requested() => End::Stopped,
            end => end,
        };
        // Whatever the script left running goes with it.
        kill_group(pid);
        if exited.is_none() {
            let _ = child.wait().await;
        }
        if !matches!(end, End::Flooded { .. } | End::Stopped)
            && let Some(text) = batch.take(true)
        {
            let _ = self.deliver(&announce, &id, &mut limit, text);
        }
        drop(listed);
        // Something the script left in another process group may hold the pipe open.
        let wrote_stderr = match stderr {
            Some(task) => tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .is_ok_and(|wrote| wrote.unwrap_or(false)),
            None => false,
        };
        if let End::Exited(Some(code)) = end {
            file.line(&format!("[exited with code {code}]"));
        }
        self.close(announce, &id, &output, end, &limit, wrote_stderr);
    }

    /// Tells the session of `text`, unless the script prints faster than it may: then the event
    /// is held back, and a script held back too long ends the watch.
    fn deliver(
        &self,
        announce: &Announce,
        id: &str,
        limit: &mut Limit,
        text: String,
    ) -> Option<End> {
        let now = Instant::now();
        match limit.admit(now) {
            Admit::Pass(held) => {
                let text = match held {
                    0 => text,
                    held => format!(
                        "[{held} events suppressed \u{2014} output rate too high. Consider using \
                         TaskStop to restart this monitor with a more selective filter.]\n{text}"
                    ),
                };
                announce.post(self.event(id, text));
                None
            }
            Admit::Held => None,
            Admit::Flooded { suppressed, over } => Some(End::Flooded { suppressed, over }),
        }
    }

    /// The notification of an event: its text, in the shape of Claude Code's.
    fn event(&self, id: &str, text: String) -> Finished {
        Finished::event(id.into(), self.description.clone(), text)
    }

    /// Tells the session how the watch ended and lets it go.
    fn close(
        &self,
        announce: Announce,
        id: &str,
        output: &std::path::Path,
        end: End,
        limit: &Limit,
        stderr: bool,
    ) {
        let events = limit.delivered;
        let report = match end {
            End::Stopped => return,
            End::Flooded { suppressed, over } => self.event(
                id,
                format!(
                    "[Monitor stopped \u{2014} too much output ({suppressed} events suppressed \
                     over {}s). Restart with a more selective source.]",
                    over.as_secs()
                ),
            ),
            End::Expired => {
                let after = duration(self.timeout);
                let text = match events {
                    0 => {
                        let note = match stderr {
                            true => format!(
                                "Its command wrote to stderr, which isn't delivered as events \
                                 and may mean it failed: see `{}`. ",
                                output.display()
                            ),
                            false => String::new(),
                        };
                        format!(
                            "[Monitor expired after {after} with no events delivered. {note}\
                             Re-arm it if you still need the watch \u{2014} and widen the filter \
                             if silence was unexpected.]"
                        )
                    }
                    1 => format!(
                        "[Monitor expired after {after} with 1 event delivered. Re-arm it if you \
                         still need the watch.]"
                    ),
                    events => format!(
                        "[Monitor expired after {after} with {events} events delivered. Re-arm \
                         it if you still need the watch.]"
                    ),
                };
                self.event(id, text)
            }
            End::Exited(code) => {
                let exit = code
                    .map(|code| format!(" (exit {code})"))
                    .unwrap_or_default();
                let (status, summary) = match code {
                    Some(0) if limit.produced => (
                        "completed",
                        format!("Monitor \"{}\" stream ended", self.description),
                    ),
                    Some(0) => (
                        "completed",
                        format!(
                            "Monitor \"{}\" ended without producing output{exit}",
                            self.description
                        ),
                    ),
                    _ => (
                        "failed",
                        format!("Monitor \"{}\" script failed{exit}", self.description),
                    ),
                };
                let notification = format!(
                    "{SYSTEM_NOTIFICATION}<task-notification>\n<task-id>{id}</task-id>\n<tool-use-id>{}</tool-use-id>\n\
                     <output-file>{}</output-file>\n<status>{status}</status>\n\
                     <summary>{}</summary>\n</task-notification>",
                    self.tool_use,
                    output.display(),
                    escape_xml(&summary)
                );
                let outcome = match status {
                    "completed" => Ok(summary),
                    _ => Err(summary),
                };
                Finished::told(id.into(), self.description.clone(), outcome, notification)
            }
        };
        announce.finish(report);
    }
}

/// The next bytes of the script's stdout; `None` at its end. Pends forever once it ended.
async fn read(stdout: &mut Option<tokio::process::ChildStdout>, chunk: &mut [u8]) -> Option<usize> {
    let Some(pipe) = stdout else {
        return std::future::pending().await;
    };
    match pipe.read(chunk).await {
        Ok(0) | Err(_) => None,
        Ok(bytes) => Some(bytes),
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// `text` cut after `chars` characters, with `mark` where it was cut.
fn cut(text: &str, chars: usize, mark: &str) -> String {
    match text.char_indices().nth(chars) {
        Some((at, _)) => format!("{}{mark}", &text[..at]),
        None => text.to_string(),
    }
}

/// The lines of stdout not yet told. Past [`EVENT_CHARS`], lines are only counted.
#[derive(Default)]
struct Batch {
    /// A line without its end yet.
    partial: Vec<u8>,
    lines: Vec<String>,
    /// The characters of `lines`, with a line end between each.
    chars: usize,
    /// Lines left out past [`EVENT_CHARS`].
    dropped: usize,
}

impl Batch {
    fn push(&mut self, bytes: &[u8]) {
        self.partial.extend_from_slice(bytes);
        while let Some(at) = self.partial.iter().position(|&byte| byte == b'\n') {
            let line = self.partial.drain(..=at).collect::<Vec<_>>();
            self.line(&line);
        }
        if self.partial.len() > PARTIAL_BYTES {
            let excess = self.partial.len() - PARTIAL_BYTES;
            self.partial.drain(..excess);
        }
    }

    fn line(&mut self, bytes: &[u8]) {
        let line = String::from_utf8_lossy(bytes);
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if self.chars >= EVENT_CHARS {
            self.dropped += 1;
            return;
        }
        let line = cut(line, LINE_CHARS, "...(truncated)");
        self.chars += line.chars().count() + usize::from(!self.lines.is_empty());
        self.lines.push(line);
    }

    fn has_lines(&self) -> bool {
        !self.lines.is_empty()
    }

    /// The text of one event, if a line waits; at the `end` of the stream, with the line that
    /// had no end.
    fn take(&mut self, end: bool) -> Option<String> {
        if end {
            let partial = std::mem::take(&mut self.partial);
            self.line(&partial);
        }
        if self.lines.is_empty() {
            return None;
        }
        let text = self.lines.join("\n");
        let dropped = std::mem::take(&mut self.dropped);
        self.lines.clear();
        self.chars = 0;
        let mut text = cut(&text, EVENT_CHARS, "\n...(truncated)");
        if dropped > 0 && !text.ends_with("...(truncated)") {
            text.push_str("\n...(truncated)");
        }
        Some(text)
    }
}

/// The output file of a monitor: its stdout as it comes, its stderr line by line after
/// `[stderr] `, and how it ended; nothing more past [`FILE_BYTES`].
#[derive(Clone)]
struct OutputFile(Option<Arc<std::sync::Mutex<(std::fs::File, u64)>>>);

impl OutputFile {
    fn open(path: &std::path::Path) -> Self {
        let file = std::fs::OpenOptions::new().append(true).open(path).ok();
        Self(file.map(|file| Arc::new(std::sync::Mutex::new((file, 0)))))
    }

    fn write(&self, bytes: &[u8]) {
        use std::io::Write;
        let Some(shared) = &self.0 else { return };
        let mut guard = shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (file, written) = &mut *guard;
        if *written + bytes.len() as u64 <= FILE_BYTES && file.write_all(bytes).is_ok() {
            *written += bytes.len() as u64;
        }
    }

    fn line(&self, text: &str) {
        self.write(format!("{text}\n").as_bytes());
    }

    /// Copies the stderr of the script, each line after `[stderr] `; whether it wrote any.
    async fn stderr(self, mut pipe: tokio::process::ChildStderr) -> bool {
        let mut chunk = vec![0u8; 8192];
        let mut wrote = false;
        let mut at_start = true;
        while let Ok(read) = pipe.read(&mut chunk).await {
            if read == 0 {
                break;
            }
            wrote = true;
            let mut text = Vec::with_capacity(read + 16);
            for &byte in &chunk[..read] {
                if at_start {
                    text.extend_from_slice(b"[stderr] ");
                }
                text.push(byte);
                at_start = byte == b'\n';
            }
            self.write(&text);
        }
        if !at_start {
            self.write(b"\n");
        }
        wrote
    }
}

/// What [`Limit::admit`] decides of an event.
#[derive(Debug, PartialEq, Eq)]
enum Admit {
    /// Told, after this many held back since the last one told.
    Pass(u32),
    Held,
    /// Held back without a pause for too long: the watch ends.
    Flooded {
        suppressed: u32,
        over: Duration,
    },
}

/// A bucket of [`BURST`] events, one more every [`REFILL`].
struct Limit {
    tokens: u32,
    refilled: Instant,
    /// When the last event came.
    last: Instant,
    /// Since when events are held back without a pause.
    flooding: Option<Instant>,
    /// Held back since the last one told.
    held: u32,
    delivered: u32,
    /// Whether the script printed anything at all.
    produced: bool,
}

impl Limit {
    fn new(now: Instant) -> Self {
        Self {
            tokens: BURST,
            refilled: now,
            last: now,
            flooding: None,
            held: 0,
            delivered: 0,
            produced: false,
        }
    }

    fn refill(&mut self, now: Instant) {
        let periods = (now - self.refilled).as_millis() / REFILL.as_millis();
        if periods > 0 {
            let periods = u32::try_from(periods).unwrap_or(u32::MAX);
            self.tokens = self.tokens.saturating_add(periods).min(BURST);
            self.refilled += REFILL * periods;
        }
    }

    fn admit(&mut self, now: Instant) -> Admit {
        self.produced = true;
        self.refill(now);
        if now - self.last > REFILL * 3 || self.tokens == BURST {
            self.flooding = None;
        }
        self.last = now;
        if self.tokens > 0 {
            self.tokens -= 1;
            self.delivered += 1;
            return Admit::Pass(std::mem::take(&mut self.held));
        }
        self.held += 1;
        let since = *self.flooding.get_or_insert(now);
        if now - since > FLOODING {
            return Admit::Flooded {
                suppressed: self.held,
                over: now - since,
            };
        }
        Admit::Held
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::{Background, Caller};

    /// A monitor of session `s`, its shells and where its reports arrive.
    fn monitor(dir: &std::path::Path) -> (Monitor, Arc<Shells>, Arc<Background>) {
        let background = Background::new();
        let shells = Shells::announced(dir.join("tasks"), background.clone());
        let monitor = Monitor::new(Bash::new(dir.to_path_buf()), shells.clone());
        (monitor, shells, background)
    }

    async fn start(monitor: &Monitor, input: Value) -> Result<String, String> {
        let caller = Caller {
            session: "s".into(),
            call: "toolu_1".into(),
            ..Caller::default()
        };
        CALLER.scope(caller, monitor.call(input)).await
    }

    /// Every report of session `s` until nothing runs for it.
    async fn reports(background: &Background) -> Vec<Finished> {
        let mut all = Vec::new();
        loop {
            let some = tokio::time::timeout(Duration::from_secs(20), background.wait("s", true))
                .await
                .expect("the monitor ends");
            if some.is_empty() {
                return all;
            }
            all.extend(some);
        }
    }

    #[tokio::test]
    async fn each_line_is_an_event_and_the_exit_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let (monitor, _shells, background) = monitor(dir.path());

        let started = start(
            &monitor,
            json!({
                "command": "echo tick 1; sleep 0.5; echo tick 2; echo tick 3; echo oops >&2; exit 3",
                "description": "ticks",
                "timeout_ms": 60000
            }),
        )
        .await
        .unwrap();

        assert!(
            started.starts_with("Monitor started (task b1, expires in 1m unless"),
            "{started}"
        );
        let reports = reports(&background).await;
        let texts = reports
            .iter()
            .map(Finished::notification)
            .collect::<Vec<_>>();
        assert_eq!(texts.len(), 3, "{texts:#?}");
        assert!(
            texts
                .iter()
                .all(|text| text.starts_with(SYSTEM_NOTIFICATION))
        );
        let texts = texts
            .iter()
            .map(|text| &text[SYSTEM_NOTIFICATION.len()..])
            .collect::<Vec<_>>();
        assert_eq!(
            texts[0],
            "<task-notification>\n<task-id>b1</task-id>\n<summary>Monitor event: \"ticks\"</summary>\n\
             <event>tick 1</event>\n</task-notification>"
        );
        assert!(
            texts[1].contains("<event>tick 2\ntick 3</event>"),
            "{}",
            texts[1]
        );
        let output = dir.path().join("tasks/b1.output");
        assert_eq!(
            texts[2],
            format!(
                "<task-notification>\n<task-id>b1</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n\
                 <output-file>{}</output-file>\n<status>failed</status>\n\
                 <summary>Monitor \"ticks\" script failed (exit 3)</summary>\n</task-notification>",
                output.display()
            )
        );
        let file = std::fs::read_to_string(output).unwrap();
        for line in ["tick 1\n", "tick 2\n", "tick 3\n", "[stderr] oops\n"] {
            assert!(file.contains(line), "{file}");
        }
        assert!(file.ends_with("[exited with code 3]\n"), "{file}");
    }

    #[tokio::test]
    async fn a_silent_script_and_an_expired_one_say_so() {
        let dir = tempfile::tempdir().unwrap();
        let (monitor, _shells, background) = monitor(dir.path());

        start(
            &monitor,
            json!({ "command": "true", "description": "quiet", "timeout_ms": 60000 }),
        )
        .await
        .unwrap();
        let quiet = reports(&background).await;
        assert_eq!(quiet.len(), 1);
        assert!(
            quiet[0]
                .notification()
                .contains("<status>completed</status>\n<summary>Monitor \"quiet\" ended without producing output (exit 0)</summary>"),
            "{}",
            quiet[0].notification()
        );

        start(
            &monitor,
            json!({ "command": "echo hi; sleep 30", "description": "slow", "timeout_ms": 1000 }),
        )
        .await
        .unwrap();
        let slow = reports(&background).await;
        let texts = slow.iter().map(Finished::notification).collect::<Vec<_>>();
        assert_eq!(texts.len(), 2, "{texts:#?}");
        assert!(texts[0].contains("<event>hi</event>"));
        assert!(
            texts[1].contains(
                "<event>[Monitor expired after 1s with 1 event delivered. Re-arm it if you still \
                 need the watch.]</event>"
            ),
            "{}",
            texts[1]
        );
    }

    #[tokio::test]
    async fn task_stop_ends_a_monitor_quietly() {
        let dir = tempfile::tempdir().unwrap();
        let (monitor, shells, background) = monitor(dir.path());

        start(
            &monitor,
            json!({ "command": "sleep 30", "description": "long", "timeout_ms": 60000 }),
        )
        .await
        .unwrap();
        let stopped = shells.stop("b1").unwrap();

        assert_eq!(stopped, "Successfully stopped task: b1 (sleep 30)");
        assert!(reports(&background).await.is_empty());
        assert!(shells.stop("b1").is_err(), "no longer running");
    }

    #[tokio::test]
    async fn a_monitor_needs_a_command() {
        let dir = tempfile::tempdir().unwrap();
        let (monitor, _shells, _background) = monitor(dir.path());
        let error = start(&monitor, json!({ "description": "d", "timeout_ms": 1000 }))
            .await
            .unwrap_err();
        assert!(error.contains("needs a command"), "{error}");
        let escape = json!({
            "command": "true", "description": "d", "timeout_ms": 1000,
            "dangerouslyDisableSandbox": true
        });
        let error = start(&monitor, escape).await.unwrap_err();
        assert!(error.contains("dangerouslyDisableSandbox"), "{error}");
    }

    #[tokio::test]
    async fn the_monitors_of_a_session_left_behind_stop() {
        let dir = tempfile::tempdir().unwrap();
        let (monitor, shells, background) = monitor(dir.path());
        start(
            &monitor,
            json!({ "command": "sleep 30", "description": "long", "timeout_ms": 60000 }),
        )
        .await
        .unwrap();

        shells.stop_monitors("other");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(background.drain("s").is_empty(), "another session's stop");
        shells.stop_monitors("s");

        assert!(reports(&background).await.is_empty());
        assert!(shells.stop("b1").is_err(), "no longer running");
    }

    #[test]
    fn a_deadline_is_kept_within_bounds_and_written_as_claude_code_does() {
        assert_eq!(timeout(None), Duration::from_secs(300));
        assert_eq!(timeout(Some(10.0)), Duration::from_secs(1));
        assert_eq!(timeout(Some(3_600_000.0)), Duration::from_secs(600));
        assert_eq!(duration(Duration::from_millis(2_000)), "2s");
        assert_eq!(duration(Duration::from_secs(60)), "1m");
        assert_eq!(duration(Duration::from_secs(90)), "1m 30s");
    }

    #[test]
    fn lines_are_trimmed_cut_and_grouped() {
        let mut batch = Batch::default();
        batch.push(b"one\n\n  two  \nthr");
        assert_eq!(batch.take(false).as_deref(), Some("one\ntwo"));
        assert_eq!(batch.take(false), None);
        batch.push(b"ee");
        assert_eq!(batch.take(true).as_deref(), Some("three"));

        batch.push(format!("{}\n", "x".repeat(600)).as_bytes());
        let line = batch.take(false).unwrap();
        assert_eq!(line, format!("{}...(truncated)", "x".repeat(500)));
        for _ in 0..1000 {
            batch.push(format!("{}\n", "y".repeat(400)).as_bytes());
        }
        assert!(
            batch.lines.len() < 10,
            "past the cap, lines are only counted"
        );
        assert!(batch.take(false).unwrap().ends_with("\n...(truncated)"));
        assert_eq!((batch.chars, batch.dropped), (0, 0));
    }

    #[test]
    fn a_burst_passes_then_events_are_held_and_a_flood_ends_the_watch() {
        let start = Instant::now();
        let mut limit = Limit::new(start);
        for _ in 0..BURST {
            assert_eq!(limit.admit(start), Admit::Pass(0));
        }
        assert_eq!(limit.admit(start), Admit::Held);
        assert_eq!(limit.admit(start), Admit::Held);
        // One more event allowed after a refill, with the count of those held back.
        assert_eq!(limit.admit(start + REFILL), Admit::Pass(2));
        let mut now = start + REFILL;
        let ended = loop {
            now += Duration::from_millis(500);
            match limit.admit(now) {
                Admit::Flooded { suppressed, over } => break (suppressed, over),
                _ => assert!(now - start < Duration::from_secs(120), "never flooded"),
            }
        };
        assert!(ended.0 > 0 && ended.1 > FLOODING, "{ended:?}");
    }
}
