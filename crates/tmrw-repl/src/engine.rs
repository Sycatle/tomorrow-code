use std::sync::{Arc, Mutex, PoisonError};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use rquickjs::context::EvalOptions;
use rquickjs::promise::PromiseState;
use rquickjs::{Context, Ctx, Function, Object, Runtime, Value};

use crate::calls::CallLog;
use crate::host::{CallOutcome, ToolHost};
use crate::output::{EvalOutput, StoppedBy};
use crate::script::Script;
use crate::stop::StopSignal;
use crate::thrown::{SCRIPT_FILE, thrown_at};
use crate::watch::{Halt, Watch};

const PRELUDE: &str = include_str!("prelude.js");
/// The context's heap, beyond which an allocation throws `out of memory`.
const MEMORY_LIMIT: usize = 512 * 1024 * 1024;

const NEVER_SETTLES: &str = "REPL: the script awaits a promise that nothing settles: no tool call it started is still \
                             running. It was stopped. Await tool calls, or promises that settle on their own.";

/// A REPL: one QuickJS context whose globals and declarations last from one script to the next.
pub struct Repl {
    // Field order is drop order: the context goes before its runtime.
    context: Context,
    runtime: Runtime,
    inbox: Arc<Inbox>,
    watch: Arc<Watch>,
    tools: Vec<String>,
}

/// What the script's code hands to Rust while it runs: tool calls to make, lines it logged.
#[derive(Debug, Default)]
struct Inbox(Mutex<Mailbox>);

#[derive(Debug, Default)]
struct Mailbox {
    requests: Vec<Request>,
    stdout: Vec<String>,
    stderr: Vec<String>,
}

#[derive(Debug)]
struct Request {
    id: f64,
    tool: String,
    input: String,
}

impl Inbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, Mailbox> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut self.lock().requests)
    }

    fn take_logs(&self) -> (String, String) {
        let mut mailbox = self.lock();
        let stdout = std::mem::take(&mut mailbox.stdout);
        let stderr = std::mem::take(&mut mailbox.stderr);
        (joined(stdout), joined(stderr))
    }
}

fn joined(lines: Vec<String>) -> String {
    if lines.is_empty() {
        String::new()
    } else {
        lines.join("\n") + "\n"
    }
}

/// Where the script's main promise stands after a turn.
enum Progress {
    Pending,
    Returned(Option<String>),
    Threw(String),
}

impl Repl {
    pub fn new() -> rquickjs::Result<Self> {
        let runtime = Runtime::new()?;
        runtime.set_memory_limit(MEMORY_LIMIT);
        let watch = Arc::new(Watch::default());
        let ticking = Arc::clone(&watch);
        runtime.set_interrupt_handler(Some(Box::new(move || ticking.tick())));
        let context = Context::full(&runtime)?;
        let inbox = Arc::new(Inbox::default());
        context.with(|ctx| Self::install(&ctx, &inbox))?;
        Ok(Self {
            context,
            runtime,
            inbox,
            watch,
            tools: Vec::new(),
        })
    }

    fn install(ctx: &Ctx<'_>, inbox: &Arc<Inbox>) -> rquickjs::Result<()> {
        let host = Object::new(ctx.clone())?;
        let logs = Arc::clone(inbox);
        host.set(
            "log",
            Function::new(ctx.clone(), move |level: i32, text: String| {
                let mut mailbox = logs.lock();
                if level == 0 {
                    mailbox.stdout.push(text)
                } else {
                    mailbox.stderr.push(text)
                }
            })?,
        )?;
        let requests = Arc::clone(inbox);
        host.set(
            "queue",
            Function::new(ctx.clone(), move |id: f64, tool: String, input: String| {
                requests.lock().requests.push(Request { id, tool, input });
            })?,
        )?;
        let prelude: Function = ctx.eval(PRELUDE)?;
        prelude.call::<_, ()>((host,))
    }

    /// Runs `code` once in the context, outside any script's clock: globals that a host builds on
    /// its tools (a shell helper, a `tools` object).
    pub fn define(&mut self, code: &str) -> Result<(), String> {
        self.context.with(|ctx| match ctx.eval::<(), _>(code) {
            Ok(()) => Ok(()),
            Err(rquickjs::Error::Exception) => Err(Self::describe(&ctx, ctx.catch(), code)),
            Err(error) => Err(error.to_string()),
        })
    }

    /// Runs one script to its end, its stop or its time limit. Declarations, globals and values
    /// stay in the context for the next script.
    pub async fn eval(
        &mut self,
        script: &Script,
        host: &dyn ToolHost,
        stop: &StopSignal,
    ) -> EvalOutput {
        self.install_tools(host);
        self.inbox.take_requests();
        self.watch.begin(script.timeout(), stop.clone());
        let output = self.run(script, host, stop).await;
        self.watch.end();
        output
    }

    fn install_tools(&mut self, host: &dyn ToolHost) {
        let tools = host.globals();
        if tools == self.tools {
            return;
        }
        let installed = self.context.with(|ctx| -> rquickjs::Result<()> {
            let install: Function = Self::api(&ctx)?.get("install")?;
            install.call((tools.clone(),))
        });
        if installed.is_ok() {
            self.tools = tools;
        }
    }

    async fn run(&self, script: &Script, host: &dyn ToolHost, stop: &StopSignal) -> EvalOutput {
        let code = script.code();
        let mut calls = CallLog::default();
        if let Err(error) = self.turn(|ctx| Self::start(ctx, code)) {
            // A script stopped while it starts throws QuickJS's `interrupted`: the halt says why.
            return match self.watch.halt() {
                Some(halt) => self.halted(code, halt, &calls),
                None => self.finish(code).failed(error),
            };
        }
        let mut running: FuturesUnordered<BoxFuture<'_, (usize, f64, CallOutcome)>> =
            FuturesUnordered::new();
        loop {
            let progress = self.turn(|ctx| Self::progress(ctx, code));
            if let Some(halt) = self.watch.halt() {
                return self.halted(code, halt, &calls);
            }
            match progress {
                Progress::Returned(result) => return self.finish(code).returned(result),
                Progress::Threw(error) => return self.finish(code).failed(error),
                Progress::Pending => {}
            }
            for request in self.inbox.take_requests() {
                let index = calls.start(&request.tool);
                let input = serde_json::from_str(&request.input).unwrap_or(serde_json::Value::Null);
                let id = request.id;
                running.push(Box::pin(async move {
                    (index, id, host.call(request.tool, input).await)
                }));
            }
            if running.is_empty() {
                return self.finish(code).failed(NEVER_SETTLES.to_owned());
            }
            let (index, id, outcome) = tokio::select! {
                Some(done) = running.next() => done,
                () = stop.stopped() => return self.halted(code, Halt::User, &calls),
            };
            match outcome {
                CallOutcome::Returned(value) => {
                    calls.finish(index, &value);
                    self.settle(id, true, &value.to_string());
                }
                CallOutcome::Failed(error) => {
                    calls.fail(index, &error);
                    self.settle(id, false, &error);
                }
                CallOutcome::Declined => {
                    calls.decline(index);
                    let error = format!(
                        "The user declined the permission prompt for {}, so the script stopped. {}",
                        calls.tool(index),
                        calls.report()
                    );
                    return self.abandon(code).stopped(StoppedBy::Refusal, error);
                }
            }
        }
    }

    /// Runs the script's code (its start, or what a settled call resumes) under the watch.
    fn turn<R>(&self, f: impl FnOnce(&Ctx<'_>) -> R) -> R {
        self.watch.enter();
        let result = self.context.with(|ctx| f(&ctx));
        self.watch.leave();
        result
    }

    fn api<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
        ctx.globals().get("__repl")
    }

    fn start(ctx: &Ctx<'_>, code: &str) -> Result<(), String> {
        let mut options = EvalOptions::default();
        options.strict = false;
        options.promise = true;
        options.backtrace_barrier = true;
        options.filename = Some(SCRIPT_FILE.to_owned());
        let api = Self::api(ctx).map_err(|e| e.to_string())?;
        match ctx.eval_with_options::<Value, _>(code, options) {
            Ok(main) => api.set("main", main).map_err(|e| e.to_string()),
            Err(rquickjs::Error::Exception) => Err(Self::describe(ctx, ctx.catch(), code)),
            Err(error) => Err(error.to_string()),
        }
    }

    fn progress(ctx: &Ctx<'_>, code: &str) -> Progress {
        while ctx.drain_jobs().is_err() {}
        let main = Self::api(ctx).and_then(|api| api.get::<_, Value>("main"));
        let Some(promise) = main.ok().and_then(|main| main.into_promise()) else {
            return Progress::Returned(None);
        };
        match promise.state() {
            PromiseState::Pending => Progress::Pending,
            PromiseState::Resolved => {
                let completion = promise.result::<Value>().and_then(Result::ok);
                let shown = Self::api(ctx)
                    .and_then(|api| api.get::<_, Function>("show"))
                    .and_then(|show| show.call::<_, Option<String>>((completion,)));
                Progress::Returned(shown.ok().flatten())
            }
            PromiseState::Rejected => {
                let _ = promise.result::<Value>();
                Progress::Threw(Self::describe(ctx, ctx.catch(), code))
            }
        }
    }

    /// `Name: message`, then the script's statements on its stack.
    fn describe<'js>(ctx: &Ctx<'js>, error: Value<'js>, code: &str) -> String {
        let described = Self::api(ctx)
            .and_then(|api| api.get::<_, Function>("describe"))
            .and_then(|describe| describe.call::<_, Vec<String>>((error,)));
        let Ok(mut parts) = described else {
            return "Error".to_owned();
        };
        let stack = parts.pop().unwrap_or_default();
        let message = parts.pop().unwrap_or_default();
        let at = thrown_at(&stack, code);
        if at.is_empty() {
            message
        } else {
            format!("{message}\n{at}")
        }
    }

    fn settle(&self, id: f64, ok: bool, text: &str) {
        let _ = self.context.with(|ctx| -> rquickjs::Result<()> {
            let settle: Function = Self::api(&ctx)?.get("settle")?;
            settle.call((id, ok, text))
        });
    }

    fn halted(&self, code: &str, halt: Halt, calls: &CallLog) -> EvalOutput {
        match halt.message() {
            Some(error) => self.abandon(code).failed(error),
            None => {
                let error = format!(
                    "The user interrupted this script, so it stopped. {}",
                    calls.report()
                );
                self.abandon(code).stopped(StoppedBy::User, error)
            }
        }
    }

    /// The script stopped before its end: the calls it awaits are dropped with it.
    fn abandon(&self, code: &str) -> EvalOutput {
        let _ = self.context.with(|ctx| -> rquickjs::Result<()> {
            let api = Self::api(&ctx)?;
            api.set("main", Value::new_undefined(ctx.clone()))?;
            let forget: Function = api.get("forget")?;
            forget.call(())
        });
        self.inbox.take_requests();
        self.finish(code)
    }

    fn finish(&self, code: &str) -> EvalOutput {
        let (stdout, stderr) = self.inbox.take_logs();
        EvalOutput::new(code, stdout, stderr)
    }

    /// Frees what the scripts left unreachable.
    pub fn collect_garbage(&self) {
        self.runtime.run_gc();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::NoTools;
    use serde_json::{Value as Json, json};

    struct Echo;

    impl ToolHost for Echo {
        fn globals(&self) -> Vec<String> {
            vec!["Echo".into(), "Refused".into()]
        }

        fn call(&self, name: String, input: Json) -> BoxFuture<'_, CallOutcome> {
            Box::pin(async move {
                match name.as_str() {
                    "Echo" => CallOutcome::Returned(json!({ "echo": input })),
                    _ => CallOutcome::Declined,
                }
            })
        }
    }

    async fn run(repl: &mut Repl, code: &str, host: &dyn ToolHost) -> EvalOutput {
        repl.eval(&Script::new(code, None), host, &StopSignal::new())
            .await
    }

    #[tokio::test]
    async fn keeps_state_and_awaits_at_top_level() {
        let mut repl = Repl::new().unwrap();
        let first = run(&mut repl, "let n = 41\nself.log('n is %s', n)\nn", &NoTools).await;
        assert_eq!(first.result(), Some("41"));
        assert_eq!(first.stdout(), "n is 41\n");
        let second = run(&mut repl, "n += 1\nawait Promise.resolve({ n })", &NoTools).await;
        assert_eq!(second.result(), Some("{\n  \"n\": 42\n}"));
    }

    #[tokio::test]
    async fn calls_tools_and_stops_on_a_refusal() {
        let mut repl = Repl::new().unwrap();
        let echoed = run(
            &mut repl,
            "const { echo } = await Echo({ a: 1 })\necho.a",
            &Echo,
        )
        .await;
        assert_eq!(echoed.result(), Some("1"));
        let refused = run(
            &mut repl,
            "await Echo({})\nawait Refused({})\n'unreached'",
            &Echo,
        )
        .await;
        assert_eq!(refused.stopped_by(), Some(StoppedBy::Refusal));
        assert!(
            refused
                .error()
                .unwrap()
                .starts_with("The user declined the permission prompt for Refused")
        );
    }

    #[tokio::test]
    async fn quotes_the_throwing_statement() {
        let mut repl = Repl::new().unwrap();
        let out = run(
            &mut repl,
            "function f() {\n  throw new TypeError('bad')\n}\nf()",
            &NoTools,
        )
        .await;
        let error = out.error().unwrap();
        assert!(error.starts_with("TypeError: bad\nThrown at"), "{error}");
        assert!(
            error.contains("in f: throw new TypeError('bad')"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn stops_an_endless_loop_on_its_clock() {
        let mut repl = Repl::new().unwrap();
        let out = repl
            .eval(
                &Script::new("for (;;) {}", Some(50)),
                &NoTools,
                &StopSignal::new(),
            )
            .await;
        assert!(
            out.error()
                .unwrap()
                .starts_with("REPL: the script ran past 50 ms")
        );
        assert_eq!(run(&mut repl, "1 + 1", &NoTools).await.result(), Some("2"));
    }

    #[tokio::test]
    async fn stops_on_escape() {
        let mut repl = Repl::new().unwrap();
        let stop = StopSignal::new();
        stop.stop();
        let out = repl
            .eval(&Script::new("for (;;) {}", None), &NoTools, &stop)
            .await;
        assert_eq!(out.stopped_by(), Some(StoppedBy::User));
        assert!(
            out.error()
                .unwrap()
                .starts_with("The user interrupted this script, so it stopped.")
        );
    }
}
