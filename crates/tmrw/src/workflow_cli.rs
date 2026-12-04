//! `tmrw workflow <script|name>`: runs a workflow script outside a conversation. Every `agent()`
//! is a fresh `tmrw -p` of its own, at most as many at once as the machine allows; each call is
//! journaled by position, so `--resume <run>` reuses what a stopped run already got. With `--bg`
//! the run is a job of the daemon, which counts it among its places (`tmrw logs` shows it).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, PoisonError};

use clap::Args;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_core::{AgentLauncher, CallLog, CallStatus, LaunchFailure, RecordedCall, WorkflowRunner};
use tmrw_repl::StopSignal;
use tmrw_store::Journal;
use tokio::sync::Semaphore;

/// The session the journal files the runs of this command under: a run resumes only there.
const SESSION: &str = "tmrw-workflow";

#[derive(Debug, Args)]
pub struct WorkflowArgs {
    /// The script file, or the name of a workflow of `.claude/workflows` (the project's, then
    /// the user's)
    pub script: String,
    /// The value the script reads as `args`, in JSON
    #[arg(long, value_name = "JSON")]
    pub args: Option<String>,
    /// Reuse the calls of a stopped run, up to the first that changed
    #[arg(long, value_name = "RUN_ID")]
    pub resume: Option<String>,
    /// Run it as a job of the daemon
    #[arg(long)]
    pub bg: bool,
}

impl WorkflowArgs {
    /// The command line of the same run without `--bg`, for the daemon.
    pub fn foreground(&self) -> Vec<String> {
        let mut argv = vec!["workflow".to_owned(), self.script.clone()];
        if let Some(args) = &self.args {
            argv.extend(["--args".to_owned(), args.clone()]);
        }
        if let Some(run) = &self.resume {
            argv.extend(["--resume".to_owned(), run.clone()]);
        }
        argv
    }

    /// Runs the script here; returns the exit code.
    pub async fn run(
        &self,
        dirs: &tmrw_config::Dirs,
        out: &mut impl Write,
        err: &mut impl Write,
    ) -> i32 {
        match self.execute(dirs, err).await {
            Ok(result) => {
                let _ = writeln!(out, "{result}");
                0
            }
            Err(error) => {
                let _ = writeln!(err, "Error: {error}");
                1
            }
        }
    }

    async fn execute(
        &self,
        dirs: &tmrw_config::Dirs,
        err: &mut impl Write,
    ) -> Result<String, String> {
        let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let source = source(&self.script, &cwd, home.as_deref())?;
        let script = tmrw_repl::Workflow::parse(&source)?;
        let args: Value = match &self.args {
            Some(text) => serde_json::from_str(text).map_err(|error| format!("--args: {error}"))?,
            None => json!({}),
        };
        let journal = Journal::open(dirs.data().join("journal.db")).map_err(|e| e.to_string())?;
        let (run, prior) = match &self.resume {
            Some(run) => (run.clone(), journal.resumable_workflow_calls(SESSION, run)?),
            None => (
                format!("wf_{}", crate::session::uuid().replace('-', "")),
                Vec::new(),
            ),
        };
        journal
            .mark_workflow_run(SESSION, &run, true)
            .map_err(|e| e.to_string())?;
        let _ = writeln!(err, "run {run} ({})", script.meta().name);
        let log = Journaled {
            journal: Mutex::new(journal),
            run: run.clone(),
        };
        let launcher = Children::new(cwd);
        let runner = WorkflowRunner::new(&launcher, &log, prior);
        let stop = StopSignal::new();
        let outcome = tokio::select! {
            output = script.run(&args, &runner, &stop) => output,
            _ = tokio::signal::ctrl_c() => {
                stop.stop();
                Err(format!("stopped: `tmrw workflow {} --resume {run}` goes on", self.script))
            }
        };
        let _ = log
            .journal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mark_workflow_run(SESSION, &run, false);
        let output = outcome?;
        match output.error() {
            Some(error) => Err(error.to_owned()),
            None => Ok(output.result().unwrap_or(output.stdout()).to_owned()),
        }
    }
}

/// The script `named`: a file, else `.claude/workflows/<name>.js` of the project then of `home`.
fn source(named: &str, cwd: &Path, home: Option<&Path>) -> Result<String, String> {
    let file = cwd.join(named);
    if file.is_file() {
        return std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()));
    }
    let found = std::iter::once(cwd)
        .chain(home)
        .map(|root| root.join(".claude/workflows").join(format!("{named}.js")))
        .find(|path| path.is_file())
        .ok_or_else(|| format!("no workflow file or saved workflow named {named}"))?;
    std::fs::read_to_string(&found).map_err(|e| format!("{}: {e}", found.display()))
}

/// The journal of the calls of one run.
struct Journaled {
    journal: Mutex<Journal>,
    run: String,
}

impl CallLog for Journaled {
    fn record(&self, call: &RecordedCall) {
        let journal = self.journal.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = journal.record_workflow_call(SESSION, &self.run, call) {
            tracing::warn!("workflow call not journaled: {error}");
        }
    }
}

/// Each `agent()` as a `tmrw -p` of its own, a few at once.
struct Children {
    cwd: PathBuf,
    places: Semaphore,
}

impl Children {
    fn new(cwd: PathBuf) -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            cwd,
            places: Semaphore::new(cores.saturating_sub(2).clamp(1, 16)),
        }
    }
}

/// The command line of `tmrw -p` for the options of an `agent()` call.
fn agent_argv(options: &Value) -> Result<Vec<String>, String> {
    let prompt = options["prompt"]
        .as_str()
        .filter(|prompt| !prompt.trim().is_empty())
        .ok_or("agent() needs a prompt")?;
    let mut argv = vec![
        "-p".to_owned(),
        "--output-format".to_owned(),
        "json".to_owned(),
    ];
    for (option, flag) in [
        ("subagent_type", "--agent"),
        ("agentType", "--agent"),
        ("model", "--model"),
        ("effort", "--effort"),
    ] {
        if let Some(value) = options[option].as_str() {
            argv.extend([flag.to_owned(), value.to_owned()]);
        }
    }
    if let Some(schema) = options.get("schema").filter(|schema| schema.is_object()) {
        argv.extend(["--json-schema".to_owned(), schema.to_string()]);
    }
    argv.push(prompt.to_owned());
    Ok(argv)
}

/// The value of an `agent()` call from the JSON result of `tmrw -p`.
fn agent_result(stdout: &[u8]) -> Result<Value, LaunchFailure> {
    let failed = |message: String| LaunchFailure {
        status: CallStatus::Failed,
        message,
    };
    let result: Value = serde_json::from_slice(stdout)
        .map_err(|error| failed(format!("the agent gave no result: {error}")))?;
    if result["is_error"].as_bool().unwrap_or(false) {
        let errors = result["errors"].to_string();
        return Err(failed(
            result["result"].as_str().map_or(errors, str::to_owned),
        ));
    }
    Ok(
        match result
            .get("structured_output")
            .filter(|value| !value.is_null())
        {
            Some(value) => value.clone(),
            None => result["result"].clone(),
        },
    )
}

impl AgentLauncher for Children {
    fn launch(&self, options: Value) -> BoxFuture<'_, Result<Value, LaunchFailure>> {
        Box::pin(async move {
            let failed = |message: String| LaunchFailure {
                status: CallStatus::Failed,
                message,
            };
            let argv = agent_argv(&options).map_err(failed)?;
            let _place = self
                .places
                .acquire()
                .await
                .map_err(|error| failed(error.to_string()))?;
            let exe = std::env::current_exe().map_err(|error| failed(error.to_string()))?;
            let output = tokio::process::Command::new(exe)
                .args(&argv)
                .current_dir(&self.cwd)
                .env_remove("TMRW_JOB_ID")
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|error| failed(error.to_string()))?;
            agent_result(&output.stdout)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_call_becomes_a_print_run_and_its_result_a_value() {
        let argv = agent_argv(&json!({
            "prompt": "find the bugs",
            "subagent_type": "Explore",
            "schema": {"type": "object"}
        }))
        .unwrap();
        assert_eq!(
            argv,
            [
                "-p",
                "--output-format",
                "json",
                "--agent",
                "Explore",
                "--json-schema",
                r#"{"type":"object"}"#,
                "find the bugs"
            ]
        );
        assert!(agent_argv(&json!({"prompt": " "})).is_err());
        let done = br#"{"type":"result","is_error":false,"result":"two"}"#;
        assert_eq!(agent_result(done).unwrap(), json!("two"));
        let typed = br#"{"is_error":false,"result":"","structured_output":{"n":2}}"#;
        assert_eq!(agent_result(typed).unwrap(), json!({"n": 2}));
        let broken = br#"{"is_error":true,"result":"quota"}"#;
        assert_eq!(agent_result(broken).unwrap_err().message, "quota");
    }

    #[test]
    fn a_saved_workflow_is_found_by_its_name() {
        let project = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let saved = home.path().join(".claude/workflows");
        std::fs::create_dir_all(&saved).unwrap();
        std::fs::write(saved.join("audit.js"), "export const meta = {}").unwrap();
        assert!(source("audit", project.path(), Some(home.path())).is_ok());
        assert!(source("absent", project.path(), Some(home.path())).is_err());
    }
}
