//! `type: "command"`: a shell command, or an executable with `args`, that reads the event on
//! stdin and answers with its exit code, stdout and stderr.

use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use futures::future::BoxFuture;
use tmrw_sandbox::EnvScrub;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::handler::{Call, Handler, Launch, Response};

/// What is kept of each stream: enough for any answer the protocol reads (it cuts at 10,000
/// characters), and a bound on memory for a hook that prints without end. The rest is read and
/// dropped, so the hook never blocks on a full pipe.
const KEPT_BYTES: usize = 1 << 20;

/// How long the output is still read after the hook's own process exits: a process it left in
/// the background may hold its pipes open.
const PIPE_GRACE: Duration = Duration::from_secs(10);

/// The placeholders substituted in the exec form.
const PLACEHOLDERS: [&str; 3] = [
    "CLAUDE_PROJECT_DIR",
    "CLAUDE_PLUGIN_ROOT",
    "CLAUDE_PLUGIN_DATA",
];

#[derive(Debug)]
pub(crate) struct CommandHook {
    command: String,
    /// The exec form: `command` is spawned with these arguments, no shell.
    args: Option<Vec<String>>,
    /// The command as messages show it: with its arguments in the exec form.
    label: String,
    /// What the hook's own environment adds: `CLAUDE_PLUGIN_ROOT` and `CLAUDE_PLUGIN_DATA` of a
    /// plugin's hook.
    env: Vec<(String, String)>,
}

impl CommandHook {
    pub(crate) fn new(command: String, args: Option<Vec<String>>) -> Self {
        let label = match &args {
            Some(args) if !args.is_empty() => format!("{command} {}", args.join(" ")),
            _ => command.clone(),
        };
        Self {
            command,
            args,
            label,
            env: Vec::new(),
        }
    }

    /// The hook of a plugin: its environment, and its placeholders, add `env`.
    pub(crate) fn with_env(mut self, env: Vec<(String, String)>) -> Self {
        self.env = env;
        self
    }

    fn command(&self, launch: &Launch) -> Command {
        let mut command = match &self.args {
            Some(args) => {
                let mut command = Command::new(self.substitute(&self.command, launch));
                command.args(args.iter().map(|arg| self.substitute(arg, launch)));
                command
            }
            None => {
                let mut command = Command::new("/bin/sh");
                command.arg("-c").arg(&self.command);
                command
            }
        };
        // The exporters of tmrw's telemetry are not the hook's.
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("OTEL_") {
                command.env_remove(name);
            }
        }
        // `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` withholds the credentials of tmrw's environment. The hook's own
        // variables, set next, stay.
        EnvScrub::process().apply(&mut command);
        if let Some(policy) = tmrw_sandbox::EnvPolicy::process() {
            policy.apply(&mut command);
        }
        // Under the memory cap of the commands when `CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE` says so.
        let mut command =
            tmrw_sandbox::MemoryCap::confined(tmrw_sandbox::ProcessClass::Hooks, command);
        command
            .current_dir(&launch.cwd)
            .envs(launch.env.iter().map(|(name, value)| (name, value)))
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            // Its own group, out of the terminal's: a timeout or a cancel kills what it started.
            .process_group(0);
        command
    }
}

impl CommandHook {
    /// `${NAME}` of a placeholder replaced by its value, as a plain string: the hook's own
    /// first, then the session's.
    fn substitute(&self, text: &str, launch: &Launch) -> String {
        let mut text = text.to_owned();
        for name in PLACEHOLDERS {
            let pattern = format!("${{{name}}}");
            let value = self
                .env
                .iter()
                .chain(&launch.env)
                .find(|(var, _)| var == name);
            if let Some((_, value)) = value {
                text = text.replace(&pattern, value);
            }
        }
        text
    }
}

impl Handler for CommandHook {
    fn label(&self) -> &str {
        &self.label
    }

    fn key(&self) -> String {
        match &self.args {
            Some(args) => format!("command\0{}\0{}", self.command, args.join("\0")),
            None => format!("command\0{}", self.command),
        }
    }

    fn run<'a>(&'a self, call: Call<'a>, launch: &'a Launch) -> BoxFuture<'a, Response> {
        let input = call.input;
        Box::pin(async move {
            let mut child = match self.command(launch).spawn() {
                Ok(child) => child,
                Err(error) => return Response::Failed(format!("{}: {error}", self.command)),
            };
            let mut group = Group(child.id().unwrap_or_default());
            let (stdin, stdout, stderr) =
                (child.stdin.take(), child.stdout.take(), child.stderr.take());
            let (out, err) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
            let status = {
                let io = futures::future::join3(
                    async {
                        // A hook that exits without reading its input is not an error.
                        if let Some(mut stdin) = stdin {
                            let _ = stdin.write_all(input.as_bytes()).await;
                        }
                    },
                    read_bounded(stdout, &out),
                    read_bounded(stderr, &err),
                );
                tokio::pin!(io);
                let mut io_done = false;
                let mut tick = tokio::time::interval(PROGRESS_EVERY);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                tick.tick().await;
                let mut told = 0;
                let status = loop {
                    tokio::select! {
                        status = child.wait() => break status,
                        _ = &mut io, if !io_done => io_done = true,
                        _ = tick.tick(), if call.progress.is_some() => {
                            let (out, err) = (lock(&out), lock(&err));
                            if out.len() + err.len() != told {
                                told = out.len() + err.len();
                                if let Some(progress) = call.progress {
                                    (progress.0)(
                                        &String::from_utf8_lossy(&out),
                                        &String::from_utf8_lossy(&err),
                                    );
                                }
                            }
                        }
                    }
                };
                if !io_done {
                    let _ = tokio::time::timeout(PIPE_GRACE, &mut io).await;
                }
                status
            };
            // Over: what it left in the background is the user's to keep.
            group.0 = 0;
            match status {
                Ok(status) => Response::Exited {
                    code: status.code(),
                    stdout: String::from_utf8_lossy(&lock(&out)).into_owned(),
                    stderr: String::from_utf8_lossy(&lock(&err)).into_owned(),
                },
                Err(error) => Response::Failed(format!("{}: {error}", self.command)),
            }
        })
    }
}

/// How often a running hook's output so far is reported.
const PROGRESS_EVERY: Duration = Duration::from_secs(1);

fn lock(kept: &Mutex<Vec<u8>>) -> std::sync::MutexGuard<'_, Vec<u8>> {
    kept.lock().unwrap_or_else(|p| p.into_inner())
}

/// Reads `reader` to its end, keeping its first [`KEPT_BYTES`] in `kept`.
async fn read_bounded(reader: Option<impl AsyncRead + Unpin>, kept: &Mutex<Vec<u8>>) {
    let Some(mut reader) = reader else { return };
    let mut chunk = [0; 8192];
    while let Ok(read) = reader.read(&mut chunk).await {
        if read == 0 {
            break;
        }
        let mut kept = lock(kept);
        let room = KEPT_BYTES.saturating_sub(kept.len());
        kept.extend_from_slice(&chunk[..read.min(room)]);
    }
}

/// Kills a process group when dropped, while the hook runs; 0 is none.
struct Group(u32);

impl Drop for Group {
    fn drop(&mut self) {
        let Ok(pid) = i32::try_from(self.0) else {
            return;
        };
        if pid > 0 {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(dir: &std::path::Path) -> Launch {
        Launch {
            cwd: dir.to_path_buf(),
            env: vec![("CLAUDE_PROJECT_DIR".into(), dir.display().to_string())],
            http_urls: None,
            http_env: None,
            judge: None,
            mcp: None,
            network: None,
        }
    }

    async fn run(hook: &CommandHook, input: &str, dir: &std::path::Path) -> Response {
        let call = Call {
            input,
            transcript: None,
            subagent: false,
            progress: None,
        };
        hook.run(call, &launch(dir)).await
    }

    #[tokio::test]
    async fn the_shell_form_reads_stdin_and_reports_exit_code_stdout_and_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let hook = CommandHook::new(
            "cat; echo oops >&2; echo \"$CLAUDE_PROJECT_DIR\" > where; exit 3".into(),
            None,
        );
        let response = run(&hook, "{\"a\":1}", dir.path()).await;
        assert_eq!(
            response,
            Response::Exited {
                code: Some(3),
                stdout: "{\"a\":1}".into(),
                stderr: "oops\n".into(),
            }
        );
        let written = std::fs::read_to_string(dir.path().join("where")).unwrap();
        assert_eq!(written.trim(), dir.path().display().to_string());
    }

    #[tokio::test]
    async fn the_exec_form_substitutes_placeholders_and_passes_arguments_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let hook = CommandHook::new(
            "printf".into(),
            Some(vec![
                "%s|%s".into(),
                "${CLAUDE_PROJECT_DIR}".into(),
                "$HOME `x`".into(),
            ]),
        );
        let Response::Exited { stdout, .. } = run(&hook, "", dir.path()).await else {
            panic!("printf runs");
        };
        assert_eq!(stdout, format!("{}|$HOME `x`", dir.path().display()));
        assert_eq!(hook.label(), "printf %s|%s ${CLAUDE_PROJECT_DIR} $HOME `x`");
    }

    #[tokio::test]
    async fn a_missing_executable_cannot_start_and_a_missing_script_exits_127() {
        let dir = tempfile::tempdir().unwrap();
        let exec = CommandHook::new("/nonexistent/hook".into(), Some(Vec::new()));
        assert!(matches!(
            run(&exec, "", dir.path()).await,
            Response::Failed(_)
        ));
        let shell = CommandHook::new("/nonexistent/hook.sh".into(), None);
        let Response::Exited { code, stderr, .. } = run(&shell, "", dir.path()).await else {
            panic!("the shell starts");
        };
        assert_eq!(code, Some(127));
        assert!(
            stderr.contains("not found") || stderr.contains("No such file"),
            "{stderr}"
        );
    }

    #[tokio::test]
    async fn an_endless_output_is_kept_bounded_and_does_not_hang() {
        let dir = tempfile::tempdir().unwrap();
        let hook = CommandHook::new("head -c 5000000 /dev/zero | tr '\\0' x".into(), None);
        let Response::Exited { stdout, code, .. } = run(&hook, "", dir.path()).await else {
            panic!("the command runs");
        };
        assert_eq!(code, Some(0));
        assert_eq!(stdout.len(), KEPT_BYTES);
    }

    #[tokio::test]
    async fn a_hook_that_never_reads_a_large_input_still_ends() {
        let dir = tempfile::tempdir().unwrap();
        let hook = CommandHook::new("exit 0".into(), None);
        let input = "x".repeat(4 << 20);
        assert!(matches!(
            run(&hook, &input, dir.path()).await,
            Response::Exited { code: Some(0), .. }
        ));
    }

    #[tokio::test]
    async fn dropping_the_run_kills_the_hook_and_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("survived");
        let hook = CommandHook::new(
            format!("(sleep 2; touch {}) & sleep 30", marker.display()),
            None,
        );
        let cut =
            tokio::time::timeout(Duration::from_millis(300), run(&hook, "", dir.path())).await;
        assert!(cut.is_err());
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!marker.exists(), "the group was killed with the hook");
    }
}
