use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;
use tmrw_sandbox::Sandbox;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::process::Command;

use crate::shell::{DEFAULT_LIMIT, MAX_LIMIT, Shells, kill_group};
use crate::task::CALLER;
use crate::{Tool, parse_input};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_OUTPUT_CHARS: usize = 30_000;
const PREVIEW_CHARS: usize = 3_000;
/// Up to this size the output is read whole, to count its characters; past it, only the ends.
const WHOLE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Bash {
    cwd: PathBuf,
    sandbox: Option<Arc<Sandbox>>,
    shells: Option<Arc<Shells>>,
    /// The number of the next output file.
    next: Arc<AtomicUsize>,
}

impl Bash {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            sandbox: None,
            shells: None,
            next: Arc::new(AtomicUsize::new(1)),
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
            sandbox: Some(sandbox),
            ..Self::new(cwd)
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
                // The proxy and the runtime directory live as long as the sandbox: a background
                // command keeps it alive until it ends.
                let sandbox = sandbox.cloned();
                let started = shells.start(command, &input.command, limit, move || {
                    let _sandbox = sandbox;
                    let blocked = finish(run);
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
            // The output goes to a file rather than to memory: a command that prints gigabytes
            // costs disk, and only a preview is read back.
            let (path, file) = match self.output_file().await {
                Ok(created) => created,
                Err(err) => {
                    finish(run);
                    return Err(format!("Cannot create the output file: {err}"));
                }
            };
            let spawned = file.try_clone().and_then(|again| {
                command
                    .stdin(Stdio::null())
                    .stdout(file)
                    .stderr(again)
                    .kill_on_drop(true)
                    .process_group(0)
                    .spawn()
            });
            let mut child = match spawned {
                Ok(child) => child,
                Err(err) => {
                    finish(run);
                    let _ = tokio::fs::remove_file(&path).await;
                    return Err(format!("Failed to start bash: {err}"));
                }
            };
            // Kills what the command started if the call is cancelled or times out.
            let mut group = Group(child.id().unwrap_or_default());
            let status = tokio::time::timeout(Duration::from_millis(timeout), child.wait()).await;
            let blocked = finish(run);
            let Ok(status) = status else {
                drop(group);
                let _ = child.wait().await;
                let _ = tokio::fs::remove_file(&path).await;
                return Err(format!(
                    "Command timed out after {timeout} ms and was killed"
                ));
            };
            // Over: what it left running in the background (`cmd &`) is the user's to keep.
            group.0 = 0;
            let status = status.map_err(|err| format!("Failed to run command: {err}"))?;

            let mut text = report(&path)
                .await
                .map_err(|err| format!("Cannot read the output of the command: {err}"))?;
            if !blocked.is_empty() {
                text = format!("{text}\n{}", tmrw_sandbox::blocked_note(&blocked));
            }
            match status.code() {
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

/// The connections the proxy refused while the command ran. The sandbox cleans up after the
/// run when it is dropped, finished or not.
fn finish(run: Option<tmrw_sandbox::Run>) -> Vec<tmrw_sandbox::Blocked> {
    run.map(tmrw_sandbox::Run::finish).unwrap_or_default()
}

/// Kills a process group when dropped; 0 is none.
struct Group(u32);

impl Drop for Group {
    fn drop(&mut self) {
        kill_group(self.0);
    }
}

impl Bash {
    /// A new file under the session's scratch directory, private to the user.
    async fn output_file(&self) -> std::io::Result<(PathBuf, std::fs::File)> {
        let session = CALLER
            .try_with(|caller| caller.session.clone())
            .unwrap_or_default();
        let session = session
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect::<String>();
        let dir = crate::scratch_dir().join(if session.is_empty() {
            "main".into()
        } else {
            session
        });
        let next = self.next.clone();
        tokio::task::spawn_blocking(move || {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            // The output may contain secrets that the command printed.
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(&dir)?;
            loop {
                let path = dir.join(format!(
                    "bash-output-{}.txt",
                    next.fetch_add(1, Ordering::Relaxed)
                ));
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                match options.open(&path) {
                    Ok(file) => return Ok((path, file)),
                    // Another registry of the same session wrote this one.
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err),
                }
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

/// The command's output, read back from its file. Within the limit, the text, and the file is
/// removed; over it, the head and the tail around a note that gives the path.
async fn report(path: &Path) -> std::io::Result<String> {
    let len = tokio::fs::metadata(path).await?.len();
    let (head, tail, size) = if len <= WHOLE_BYTES {
        let text = clean(&tokio::fs::read(path).await?);
        let total = text.chars().count();
        if total <= MAX_OUTPUT_CHARS {
            let _ = tokio::fs::remove_file(path).await;
            return Ok(text);
        }
        let head = text.chars().take(PREVIEW_CHARS).collect::<String>();
        let tail = text.chars().skip(total - PREVIEW_CHARS).collect::<String>();
        (head, tail, format!("{total} characters"))
    } else {
        // Too big to read whole: a few bytes per character of preview, from each end.
        let window = (PREVIEW_CHARS * 4) as u64;
        let mut file = tokio::fs::File::open(path).await?;
        let mut head = vec![0; window as usize];
        let read = file.read(&mut head).await?;
        head.truncate(read);
        file.seek(std::io::SeekFrom::Start(len - window)).await?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail).await?;
        let head = clean(&head).chars().take(PREVIEW_CHARS).collect::<String>();
        let tail = clean(&tail);
        let skip = tail.chars().count().saturating_sub(PREVIEW_CHARS);
        let tail = tail.chars().skip(skip).collect::<String>();
        (head, tail, format!("{len} bytes"))
    };
    Ok(format!(
        "{head}\n\n[Output is {size}, over the {MAX_OUTPUT_CHARS} limit: only the first and last \
         {PREVIEW_CHARS} characters are shown. The full output is saved in {}. Read it with Read \
         (offset and limit) or search it with Grep instead of running the command again.]\n\n{tail}",
        path.display()
    ))
}

fn clean(raw: &[u8]) -> String {
    String::from_utf8_lossy(&strip_ansi_escapes::strip(raw)).into_owned()
}
