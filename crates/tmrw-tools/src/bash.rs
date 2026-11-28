use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;
use tmrw_sandbox::Sandbox;
use tokio::process::Command;

use crate::shell::{DEFAULT_LIMIT, MAX_LIMIT, Shells};
use crate::{Tool, parse_input};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_OUTPUT_CHARS: usize = 30_000;
const PREVIEW_CHARS: usize = 3_000;

#[derive(Clone)]
pub struct Bash {
    cwd: PathBuf,
    sandbox: Option<Arc<Sandbox>>,
    shells: Option<Arc<Shells>>,
}

impl Bash {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            sandbox: None,
            shells: None,
        }
    }

    /// Lets a call set `run_in_background`: the command then runs in `shells`, in the same
    /// sandbox as a foreground one.
    pub fn with_shells(self, shells: Arc<Shells>) -> Self {
        Self {
            shells: Some(shells),
            ..self
        }
    }

    /// Commands run in the sandbox, unless a call sets `dangerouslyDisableSandbox`. The caller
    /// decides, with the permissions, which calls may.
    pub fn sandboxed(cwd: PathBuf, sandbox: Arc<Sandbox>) -> Self {
        Self {
            cwd,
            sandbox: Some(sandbox),
            shells: None,
        }
    }
}

#[derive(Deserialize)]
struct Input {
    command: String,
    timeout: Option<u64>,
    #[serde(rename = "dangerouslyDisableSandbox")]
    dangerously_disable_sandbox: Option<bool>,
    #[serde(default)]
    run_in_background: bool,
}

impl Tool for Bash {
    fn spec(&self) -> ToolSpec {
        let mut spec = ToolSpec {
            defer_loading: false,
            name: "Bash".into(),
            description: "Executes a bash command in the session's working directory and \
                returns its combined stdout and stderr. Commands time out after 120000 ms by \
                default (600000 ms at most). Output beyond 30000 characters is written to a file: you \
                get a preview and the path, and can Read or Grep that file."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "The command to execute"
                    },
                    "timeout": {
                        "type": "number",
                        "description": "Optional timeout in milliseconds (max 600000)"
                    },
                    "description": {
                        "type": "string",
                        "description": "Clear, concise description of what this command does in 5-10 words"
                    }
                },
                "required": ["command"],
                "additionalProperties": false,
                "$schema": "http://json-schema.org/draft-07/schema#"
            }),
        };
        if self.shells.is_some() {
            spec.description.push_str(
                " With run_in_background the command runs detached and the call returns at \
                 once with a task ID and the file its output goes to: Read that file to follow \
                 the command, and stop it with TaskStop. Do not poll in a loop or sleep to wait.",
            );
            spec.input_schema["properties"]["run_in_background"] = json!({
                "type": "boolean",
                "description": "Set to true to run this command in the background. Use Read to \
                    read its output file later, and TaskStop to stop it. Its timeout is 30 \
                    minutes, or the timeout you pass (2 hours at most)."
            });
        }
        if self.sandbox.is_some() {
            spec.input_schema["properties"]["dangerouslyDisableSandbox"] = json!({
                "type": "boolean",
                "description": "Set this to true to dangerously override sandbox mode and run \
                    commands without sandboxing. It needs the sandbox_escape permission."
            });
        }
        spec
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Bash", input)?;
            // Merging stderr into stdout inside the shell keeps both streams in emission order.
            let script = format!("exec 2>&1; {}", input.command);
            let sandbox = self
                .sandbox
                .as_ref()
                .filter(|_| input.dangerously_disable_sandbox != Some(true));
            let (mut command, run) = match sandbox {
                Some(sandbox) => {
                    let (command, run) = sandbox
                        .wrap(&script)
                        .await
                        .map_err(|err| format!("Failed to start the sandbox: {err}"))?;
                    (command, Some(run))
                }
                None => {
                    let mut command = Command::new("bash");
                    command.arg("-c").arg(&script);
                    (command, None)
                }
            };
            command.current_dir(&self.cwd);
            if input.run_in_background {
                let shells = self
                    .shells
                    .as_ref()
                    .ok_or("run_in_background is not available in this session")?;
                let limit = input
                    .timeout
                    .map_or(DEFAULT_LIMIT, Duration::from_millis)
                    .min(MAX_LIMIT);
                let sandbox = sandbox.cloned();
                let started = shells.start(command, &input.command, limit, move || {
                    let blocked = finish(sandbox.as_ref(), run);
                    (!blocked.is_empty()).then(|| tmrw_sandbox::blocked_note(&blocked))
                })?;
                return Ok(format!(
                    "Command running in background with ID: {}. Output is being written to: {}\n\
                     Read that file to follow it: a last line `[Command exited with code N]` \
                     tells that it is over. Stop it with TaskStop.",
                    started.id,
                    started.output.display()
                ));
            }
            let timeout = input
                .timeout
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .min(MAX_TIMEOUT_MS);
            let child = command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn();
            let output = match child {
                Ok(child) => {
                    tokio::time::timeout(Duration::from_millis(timeout), child.wait_with_output())
                        .await
                }
                Err(err) => {
                    finish(sandbox, run);
                    return Err(format!("Failed to start bash: {err}"));
                }
            };
            let blocked = finish(sandbox, run);
            let output = output
                .map_err(|_| format!("Command timed out after {timeout} ms and was killed"))?
                .map_err(|err| format!("Failed to run command: {err}"))?;

            // stderr is only non-empty when bash fails to parse the command before the redirect.
            let raw = [output.stdout, output.stderr].concat();
            let mut text =
                limit_output(String::from_utf8_lossy(&strip_ansi_escapes::strip(raw)).into_owned())
                    .await;
            if !blocked.is_empty() {
                text = format!("{text}\n{}", tmrw_sandbox::blocked_note(&blocked));
            }
            match output.status.code() {
                // curl and friends exit 0 on the proxy's 403, but the command did not get what it
                // asked for: report it as refused.
                Some(0) if !blocked.is_empty() => Err(text),
                Some(0) => Ok(text),
                Some(code) => Err(format!("Exit code {code}\n{text}")),
                None => Err(format!("Command terminated by a signal\n{text}")),
            }
        })
    }
}

/// The connections the proxy refused while the command ran; cleans up after the sandbox.
fn finish(
    sandbox: Option<&Arc<Sandbox>>,
    run: Option<tmrw_sandbox::Run>,
) -> Vec<tmrw_sandbox::Blocked> {
    match (sandbox, run) {
        (Some(sandbox), Some(run)) => sandbox.finish(run),
        _ => Vec::new(),
    }
}

/// Output over the limit is written in full to a file; the model gets a preview and the path.
async fn limit_output(text: String) -> String {
    let total = text.chars().count();
    if total <= MAX_OUTPUT_CHARS {
        return text;
    }
    let head = text.chars().take(PREVIEW_CHARS).collect::<String>();
    let tail = text.chars().skip(total - PREVIEW_CHARS).collect::<String>();
    let saved = match save(&text).await {
        Ok(path) => format!(
            "The full output is saved in {}. Read it with Read (offset and limit) or search it \
             with Grep instead of running the command again.",
            path.display()
        ),
        Err(err) => format!(
            "The full output could not be saved ({err}). Run the command again with a narrower \
             scope, e.g. pipe it through head, tail or grep."
        ),
    };
    format!(
        "{head}\n\n[Output is {total} characters, over the {MAX_OUTPUT_CHARS} limit: only the first \
         and last {PREVIEW_CHARS} are shown. {saved}]\n\n{tail}"
    )
}

async fn save(text: &str) -> std::io::Result<PathBuf> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = crate::scratch_dir();
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    // The output may contain secrets that the command printed.
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    let path = dir.join(format!(
        "bash-output-{}.txt",
        COUNTER.fetch_add(1, Ordering::Relaxed) + 1
    ));
    tokio::fs::write(&path, text).await?;
    Ok(path)
}
