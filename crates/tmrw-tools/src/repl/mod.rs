//! `REPL`, the code mode tool (#85): a script calls the session's tools as async functions, each
//! call going through the tool as registered (its hooks, the permissions, a question when one is
//! asked), one by one.

mod shape;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;
use tmrw_repl::{CallOutcome, EvalOutput, Script, StopSignal, ToolHost};

use crate::shell::Shells;
use crate::task::{CALLER, Caller, Finished};
use crate::{APPROVER, PROGRESS, Refusal, SHELF, Tool, ToolRegistry, parse_input};

pub const NAME: &str = "REPL";

const SHELL: &str = include_str!("shell.js");
/// About how many characters of each part of the output (what was logged, the result, the error)
/// the model reads: the head and the tail, the middle elided.
pub const PART_CHARS: usize = 10_000;
/// How long a script runs before the async lane dispatches it, as Claude Code waits.
const DISPATCH_AFTER: Duration = Duration::from_secs(30);
/// The most scripts that run on dispatched at once.
const MAX_PENDING: usize = 20;

const DESCRIPTION: &str = "Execute JavaScript code with access to Claude Code tools

## Declarations
REPL is your programming interface to Claude Code's tools. Use it to loop, branch, and compose tool calls with code.

## How to Use
Write JavaScript that calls tools as async functions:
```javascript
const { filenames } = await Glob({ pattern: 'src/**/*.ts' })
for (const f of filenames) {
  const { file } = await Read({ file_path: f })
  if (file.content.includes('oldName')) {
    await Edit({ file_path: f, old_string: 'oldName', new_string: 'newName', replace_all: true })
  }
}
```

**IMPORTANT: Batch ALL operations into ONE REPL call.** Don't make multiple separate REPL calls - write a complete script that does everything.

## Available Tools
All tools work as async functions: `Read`, `Write`, `Edit`, `Glob`, `Grep`, `Bash`, etc. MCP tools are callable by their full name (e.g. `await mcp__slack__slack_send_message({...})`).
```javascript
const { filenames } = await Glob({ pattern: '*.ts' })
const { file } = await Read({ file_path: 'config.json' })
await Edit({ file_path: 'foo.ts', old_string: 'old', new_string: 'new' })
const { stdout } = await $`git status --short`
```
- Use `Promise.all()` for parallel operations
- Variables persist across REPL calls
- Last expression is returned as the result

A script's output is its last expression's value plus anything it `self.log(...)`s along the way. What it returns is added to your context and stays there; the value itself stays in the REPL whether you return it or not. So return what you want to read now, and keep the rest in variables to slice or search later.
To keep a long output out of your context, return `preview(out)` or `preview(out, 2000)` instead of the output itself: it gives the first characters.
`$` runs a shell command through the Bash tool ($ throws on a non-zero exit, as Bun.$ does; use (await $`cmd`.nothrow()).exitCode to inspect it instead). Skills load with `await tools.Skill({skill: \"name\"})`.
A call's result is a `<repl-output>` element: `<log>` lines, then the `<result>` (or `<error>`).
`&`, `<` and `>` are shown to you as `&amp;`, `&lt;` and `&gt;`. That's only how output is shown: your files and values aren't changed, so write the plain characters in your code.";

/// The tools a script may call: the session's, as registered, read at each script so that a
/// deferred tool that joined since is there.
#[derive(Clone, Default)]
pub struct ReplTools(Arc<RwLock<Option<Arc<ToolRegistry>>>>);

impl ReplTools {
    /// The registry whose tools the scripts call, once it is built.
    pub fn serve(&self, registry: ToolRegistry) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(registry));
    }

    /// `REPL` itself is left out: a script does not start another.
    fn snapshot(&self) -> Vec<Arc<dyn Tool>> {
        let registry = self
            .0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        registry.map_or_else(Vec::new, |registry| {
            registry
                .callable()
                .into_iter()
                .filter(|tool| tool.spec().name != NAME)
                .collect()
        })
    }
}

pub struct Repl {
    inner: Arc<Inner>,
    /// The async lane: a script still running after a while goes on in the background.
    lane: Option<Lane>,
}

struct Inner {
    engine: tokio::sync::Mutex<Option<tmrw_repl::Repl>>,
    tools: ReplTools,
    stop: Mutex<StopSignal>,
    /// The number of the last script, which its output and its receipt carry.
    evals: AtomicU64,
    /// The scripts dispatched that have not ended.
    pending: Arc<AtomicUsize>,
    /// The label of each script dispatched that has not ended, by number.
    live: Arc<Mutex<BTreeMap<u64, String>>>,
}

/// Where a dispatched script goes on: with the background commands, which `TaskStop` stops.
struct Lane {
    shells: Arc<Shells>,
    after: Duration,
    /// Whether the lane is open now: in a mode that asks, every call waits for its script.
    open: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Told the output of a dispatched script when it ends, for the `PostToolUse` hooks.
    late: Option<Arc<dyn LateOutput>>,
}

/// What a dispatched script's late output goes to: the `PostToolUse` hooks of Claude Code, which
/// read the output of the `REPL` call when the script ends, not the `(dispatched #N)` it returned.
pub trait LateOutput: Send + Sync {
    fn ended(&self, caller: Caller, input: Value, output: String) -> BoxFuture<'static, ()>;
}

#[derive(Deserialize)]
struct Input {
    code: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

impl Repl {
    pub fn new(tools: ReplTools) -> Self {
        Self {
            inner: Arc::new(Inner {
                engine: tokio::sync::Mutex::new(None),
                tools,
                stop: Mutex::new(StopSignal::new()),
                evals: AtomicU64::new(0),
                pending: Arc::new(AtomicUsize::new(0)),
                live: Arc::default(),
            }),
            lane: None,
        }
    }

    /// Claude Code 2.1.330's async lane: a script still running after [`DISPATCH_AFTER`] returns
    /// `(dispatched #N)` and runs on with the background commands, which `TaskStop` stops; its
    /// output arrives later as an `<event kind="repl-eval" eval="N">`. At most [`MAX_PENDING`]
    /// scripts run on so. `open` says, call by call, whether the lane is open: in a mode that
    /// asks for permission, every call waits for its script and returns its output.
    pub fn with_async_lane(
        mut self,
        shells: Arc<Shells>,
        open: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        self.lane = Some(Lane {
            shells,
            after: DISPATCH_AFTER,
            open,
            late: None,
        });
        self
    }

    /// Tells `late` the output of each script the async lane dispatched, when it ends.
    pub fn with_late_output(mut self, late: Arc<dyn LateOutput>) -> Self {
        if let Some(lane) = &mut self.lane {
            lane.late = Some(late);
        }
        self
    }

    /// `Poll`: tells which dispatched scripts still run.
    pub fn poll(&self) -> ReplPoll {
        ReplPoll(self.inner.live.clone())
    }

    /// Esc: stops the running script, which answers with `stoppedBy: "user"`.
    pub fn stop(&self) {
        self.inner
            .stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stop();
    }

    async fn run_here(&self, input: Input) -> Result<String, String> {
        let (failed, children) = self.inner.clone().run(input, StopSignal::new()).await;
        let text = wrap(None, &children);
        match failed {
            true => Err(text),
            false => Ok(text),
        }
    }

    async fn dispatch(&self, lane: &Lane, input: Input, raw: Value) -> Result<String, String> {
        if self.inner.pending.load(Ordering::SeqCst) >= MAX_PENDING {
            return Err(format!(
                "{MAX_PENDING} REPL scripts are still running. Wait for one of them to end, or \
                 stop one with TaskStop, before you send another."
            ));
        }
        let eval = self.inner.evals.fetch_add(1, Ordering::SeqCst) + 1;
        let label = input
            .description
            .clone()
            .unwrap_or_else(|| format!("REPL script #{eval}"));
        let stop = StopSignal::new();
        let mut work = carried(self.inner.clone().run(input, stop.clone()));
        if let Ok((failed, children)) = tokio::time::timeout(lane.after, &mut work).await {
            let text = wrap(Some(eval), &children);
            return match failed {
                true => Err(text),
                false => Ok(text),
            };
        }
        let pending = Pending::hold(self.inner.pending.clone());
        let live = Listing::enter(self.inner.live.clone(), eval, label.clone());
        let gate = lane.late.clone();
        let caller = CALLER.try_with(Clone::clone).unwrap_or_default();
        let late: BoxFuture<'static, Result<String, String>> = Box::pin(async move {
            let (_, children) = work.await;
            drop((pending, live));
            if let Some(gate) = gate {
                gate.ended(caller, raw, wrap(Some(eval), &children)).await;
            }
            Ok(children)
        });
        let tell: Tell = Box::new(move |id, label, outcome, output| {
            Finished::repl_eval(id, label, eval, outcome, output)
        });
        lane.shells
            .adopt_with(&label, late, Box::new(move || stop.stop()), tell)?;
        Ok(format!("(dispatched #{eval})"))
    }
}

impl Inner {
    /// Runs the script and gives whether it failed and the children of its output element.
    fn run(self: Arc<Self>, input: Input, stop: StopSignal) -> BoxFuture<'static, (bool, String)> {
        Box::pin(async move {
            let mut engine = self.engine.lock().await;
            if engine.is_none() {
                let started = tmrw_repl::Repl::new()
                    .map_err(|e| format!("REPL: the engine did not start: {e}"))
                    .and_then(|mut repl| repl.define(SHELL).map(|()| repl));
                match started {
                    Ok(repl) => *engine = Some(repl),
                    Err(error) => return (true, format!("<error>{}</error>\n", escape(&error))),
                }
            }
            let Some(repl) = engine.as_mut() else {
                return (
                    true,
                    "<error>REPL: the engine did not start</error>\n".to_owned(),
                );
            };
            *self.stop.lock().unwrap_or_else(PoisonError::into_inner) = stop.clone();
            let host = Host {
                tools: self.tools.snapshot(),
                refused: Mutex::default(),
            };
            let output = repl
                .eval(&Script::new(input.code, input.timeout_ms), &host, &stop)
                .await;
            let refused = host
                .refused
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner);
            (output.error().is_some(), render(&output, &refused))
        })
    }
}

/// What tells the session of a dispatched script that ended.
type Tell =
    Box<dyn FnOnce(String, String, Result<String, String>, &std::path::Path) -> Finished + Send>;

/// A dispatched script, counted until it ends or is stopped.
struct Pending(Arc<AtomicUsize>);

impl Pending {
    fn hold(count: Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A dispatched script in the list `Poll` reads, until it ends or is stopped.
struct Listing(Arc<Mutex<BTreeMap<u64, String>>>, u64);

impl Listing {
    fn enter(live: Arc<Mutex<BTreeMap<u64, String>>>, eval: u64, label: String) -> Self {
        live.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(eval, label);
        Self(live, eval)
    }
}

impl Drop for Listing {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.1);
    }
}

/// Reads the state of the scripts `REPL` dispatched: a `repl-status` element, without waiting.
pub struct ReplPoll(Arc<Mutex<BTreeMap<u64, String>>>);

impl Tool for ReplPoll {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: "Poll".into(),
            description:
                "Reports whether the REPL scripts that were dispatched are still running. \
                Their output arrives by itself when they end: use this to check, not to wait."
                    .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "eval": {
                        "type": "integer",
                        "description": "The number N of a `(dispatched #N)` script; omit to list all"
                    }
                },
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let only = input.get("eval").and_then(Value::as_u64);
            let live = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let state = |eval: u64, label: &str| {
                format!(
                    "<script eval=\"{eval}\" status=\"running\">{}</script>\n",
                    escape(label)
                )
            };
            let body = match only {
                Some(eval) => match live.get(&eval) {
                    Some(label) => state(eval, label),
                    None => format!(
                        "<script eval=\"{eval}\" status=\"ended\">Not running: it ended, or never was dispatched.</script>\n"
                    ),
                },
                None if live.is_empty() => "No REPL script is running.\n".to_owned(),
                None => live
                    .iter()
                    .map(|(eval, label)| state(*eval, label))
                    .collect(),
            };
            Ok(format!("<repl-status>\n{body}</repl-status>"))
        })
    }
}

/// `work` with what the call it starts in reads from its task (the caller, who answers the
/// questions, the output shelf, the progress sink): a dispatched script goes on in another task.
fn carried<T: Send + 'static>(work: BoxFuture<'static, T>) -> BoxFuture<'static, T> {
    let mut work = work;
    if let Ok(sink) = PROGRESS.try_with(Arc::clone) {
        work = Box::pin(PROGRESS.scope(sink, work));
    }
    if let Ok(shelf) = SHELF.try_with(Clone::clone) {
        work = Box::pin(SHELF.scope(shelf, work));
    }
    if let Ok(approver) = APPROVER.try_with(Arc::clone) {
        work = Box::pin(APPROVER.scope(approver, work));
    }
    if let Ok(caller) = CALLER.try_with(Clone::clone) {
        work = Box::pin(CALLER.scope(caller, work));
    }
    work
}

/// The `<repl-output>` element around `children`, with the script's number when it has one.
fn wrap(eval: Option<u64>, children: &str) -> String {
    match eval {
        Some(eval) => format!("<repl-output eval=\"{eval}\">\n{children}</repl-output>"),
        None => format!("<repl-output>\n{children}</repl-output>"),
    }
}

impl Tool for Repl {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            defer_loading: false,
            name: NAME.into(),
            description: DESCRIPTION.into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "JavaScript code to execute. Supports top-level await. State persists across calls."
                    },
                    "description": {
                        "type": "string",
                        "description": "Clear, concise description of what this script does in active voice (5-10 words). E.g. \"Trace upgrade message to its feature flag\""
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "exclusiveMinimum": 0,
                        "maximum": 600000,
                        "description": "Optional limit on the script's own running time in milliseconds; time spent inside the tool calls it awaits is not counted (default 30000, max 600000)"
                    }
                },
                "required": ["code", "description"],
                "additionalProperties": false
            }),
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let raw = input.clone();
            let input = parse_input::<Input>(NAME, input)?;
            match self.lane.as_ref().filter(|lane| (lane.open)()) {
                Some(lane) => self.dispatch(lane, input, raw).await,
                None => self.run_here(input).await,
            }
        })
    }
}

/// The session's tools as a script's globals.
struct Host {
    tools: Vec<Arc<dyn Tool>>,
    /// The calls refused by a rule, a hook or the mode while the script ran, with their text.
    refused: Mutex<Vec<(String, String)>>,
}

impl ToolHost for Host {
    fn globals(&self) -> Vec<String> {
        self.tools.iter().map(|tool| tool.spec().name).collect()
    }

    fn call(&self, name: String, input: Value) -> BoxFuture<'_, CallOutcome> {
        Box::pin(async move {
            let Some(tool) = self.tools.iter().find(|tool| tool.spec().name == name) else {
                return CallOutcome::Failed(format!("No such tool available: {name}"));
            };
            match tool.call_reported(input.clone()).await.into_result() {
                Ok(content) => CallOutcome::Returned(shape::shape(&name, &input, content.text())),
                Err(failure) if failure.refusal() == Some(&Refusal::Person) => {
                    CallOutcome::Declined
                }
                Err(failure) => {
                    let text = failure.content().text();
                    if failure.is_denied() {
                        self.refused
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((name, text.clone()));
                    }
                    CallOutcome::Failed(text)
                }
            }
        })
    }
}

/// The children of the `<repl-output>` element the model reads.
fn render(output: &EvalOutput, refused: &[(String, String)]) -> String {
    let mut out = String::new();
    for line in output.stdout().lines() {
        out.push_str(&format!("<log>{}</log>\n", escape(&cut(line))));
    }
    for line in output.stderr().lines() {
        out.push_str(&format!(
            "<log level=\"error\">{}</log>\n",
            escape(&cut(line))
        ));
    }
    match (output.error(), output.result()) {
        (Some(error), _) => out.push_str(&format!("<error>{}</error>\n", escape(&cut(error)))),
        (None, Some(result)) => {
            out.push_str(&format!("<result>{}</result>\n", escape(&cut(result))))
        }
        (None, None) => out.push_str("<result>undefined</result>\n"),
    }
    if output.error().is_none() && !refused.is_empty() {
        let lines: Vec<String> = refused
            .iter()
            .enumerate()
            .map(|(i, (tool, text))| format!("{}. {tool}: {text}", i + 1))
            .collect();
        let note = format!("Calls refused while the script ran:\n{}", lines.join("\n"));
        out.push_str(&format!("<note>{}</note>\n", escape(&cut(&note))));
    }
    out
}

/// The head and the tail of `text`, about [`PART_CHARS`] in all.
fn cut(text: &str) -> String {
    let count = text.chars().count();
    if count <= PART_CHARS {
        return text.to_owned();
    }
    let half = PART_CHARS / 2;
    let head: String = text.chars().take(half).collect();
    let tail: String = text.chars().skip(count - half).collect();
    format!("{head} ... [{} chars elided] ... {tail}", count - 2 * half)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Failure, FileState, Grep, Read};

    /// A tool as the session registers it: each call is logged, and the policy refuses a path.
    struct Judged {
        inner: Box<dyn Tool>,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Tool for Judged {
        fn spec(&self) -> ToolSpec {
            self.inner.spec()
        }

        fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
            self.inner.call(input)
        }

        fn call_content(
            &self,
            input: Value,
        ) -> BoxFuture<'_, Result<tmrw_provider::ToolContent, Failure>> {
            let name = self.inner.spec().name;
            self.log.lock().unwrap().push(name.clone());
            if input.to_string().contains("secret") {
                let text = "Permission to use Read has been denied.";
                return Box::pin(async move { Err(Failure::denied(text, Refusal::Policy)) });
            }
            self.inner.call_content(input)
        }
    }

    #[tokio::test]
    async fn a_grep_and_read_script_is_logged_call_by_call_refused_by_the_policy_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "needle\n".repeat(5_000)).unwrap();
        std::fs::write(dir.path().join("secret.txt"), "needle").unwrap();
        let log = Arc::new(Mutex::default());
        let mut registry = ToolRegistry::new();
        registry.register(Judged {
            inner: Box::new(Grep::new(dir.path().to_path_buf())),
            log: log.clone(),
        });
        registry.register(Judged {
            inner: Box::new(Read::new(FileState::default())),
            log: log.clone(),
        });
        let tools = ReplTools::default();
        tools.serve(registry);
        let (a, secret) = (dir.path().join("a.txt"), dir.path().join("secret.txt"));
        let code = format!(
            "await Grep({{ pattern: 'needle', path: {:?}, output_mode: 'files_with_matches' }});\n\
             const {{ file }} = await Read({{ file_path: {:?} }});\n\
             try {{ await Read({{ file_path: {:?} }}) }} catch (e) {{}}\n\
             file.content",
            dir.path(),
            a,
            secret
        );
        let out = Repl::new(tools)
            .call(json!({ "code": code, "description": "t2" }))
            .await
            .unwrap();
        assert_eq!(*log.lock().unwrap(), ["Grep", "Read", "Read"]);
        assert!(out.contains("Calls refused while the script ran:"), "{out}");
        assert!(out.contains("chars elided"), "{out}");
        assert!(out.len() < 3 * PART_CHARS, "{}", out.len());
    }

    #[test]
    fn cuts_the_middle_of_a_long_part() {
        let long = "a".repeat(PART_CHARS + 10);
        let cut = cut(&long);
        assert!(cut.contains(" ... [10 chars elided] ... "));
        assert_eq!(escape("a<b>&"), "a&lt;b&gt;&amp;");
    }
}
