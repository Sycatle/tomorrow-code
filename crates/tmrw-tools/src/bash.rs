use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::ToolSpec;
use tokio::process::Command;

use crate::{Tool, parse_input};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const MAX_OUTPUT_CHARS: usize = 30_000;
const PREVIEW_CHARS: usize = 3_000;

pub struct Bash {
    cwd: PathBuf,
}

impl Bash {
    pub fn new(cwd: PathBuf) -> Self {
        Self { cwd }
    }
}

#[derive(Deserialize)]
struct Input {
    command: String,
    timeout: Option<u64>,
}

impl Tool for Bash {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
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
        }
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Bash", input)?;
            let timeout = input
                .timeout
                .unwrap_or(DEFAULT_TIMEOUT_MS)
                .min(MAX_TIMEOUT_MS);
            // Merging stderr into stdout inside the shell keeps both streams in emission order.
            let child = Command::new("bash")
                .arg("-c")
                .arg(format!("exec 2>&1; {}", input.command))
                .current_dir(&self.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|err| format!("Failed to start bash: {err}"))?;

            let output =
                tokio::time::timeout(Duration::from_millis(timeout), child.wait_with_output())
                    .await
                    .map_err(|_| format!("Command timed out after {timeout} ms and was killed"))?
                    .map_err(|err| format!("Failed to run command: {err}"))?;

            // stderr is only non-empty when bash fails to parse the command before the redirect.
            let raw = [output.stdout, output.stderr].concat();
            let text =
                limit_output(String::from_utf8_lossy(&strip_ansi_escapes::strip(raw)).into_owned())
                    .await;
            match output.status.code() {
                Some(0) => Ok(text),
                Some(code) => Err(format!("Exit code {code}\n{text}")),
                None => Err(format!("Command terminated by a signal\n{text}")),
            }
        })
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
    let dir = std::env::temp_dir().join(format!("tmrw-{}", std::process::id()));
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
