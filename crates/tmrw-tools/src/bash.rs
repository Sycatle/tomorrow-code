use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_provider::{ToolContent, ToolSpec};
use tmrw_sandbox::{EnvScrub, Sandbox};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::process::Command;

use crate::edit_diff::EditWatch;
use crate::output_cap::OutputCap;
use crate::shadow::ShadowRepo;
use crate::shell::{DEFAULT_LIMIT, MAX_LIMIT, Shells, kill_group};
use crate::task::CALLER;
use crate::workdir::{CwdMarker, WorkingDirs};
use crate::{Failure, Reported, ReportedCall, Tool, parse_input};
use tmrw_sandbox::EnvPolicy;
use tmrw_sandbox::MemoryCap;

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
/// The characters of an output shown whole, by default: Claude Code's limit.
const DEFAULT_OUTPUT_CHARS: usize = 30_000;
/// The most `bashOutputMaxChars` may raise it to.
pub const MAX_OUTPUT_CHARS: usize = 128_000;
/// The least it may lower it to.
pub const MIN_OUTPUT_CHARS: usize = 4_000;
const PREVIEW_CHARS: usize = 3_000;
/// Up to this size the output is read whole, to count its characters; past it, only the ends.
const WHOLE_BYTES: u64 = 4 * 1024 * 1024;

/// The `allowed_domains` property of Bash and Monitor.
pub(crate) fn allowed_domains_property() -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "description": "Hosts this command alone may reach (`api.example.com`, `*.example.com`), \
            when the sandbox would refuse them. They are reviewed with the command."
    })
}

#[derive(Clone)]
pub struct Bash {
    /// Where each session's commands run: `cd` in one command holds for the next ones.
    dirs: Arc<WorkingDirs>,
    sandbox: Option<Arc<Sandbox>>,
    shells: Option<Arc<Shells>>,
    /// The number of the next output file.
    next: Arc<AtomicUsize>,
    /// A script sourced before each command (`CLAUDE_ENV_FILE`): what a hook exported for the
    /// session.
    env_file: Option<PathBuf>,
    /// Folders added at the end of `PATH`: the `bin` folders of the enabled plugins.
    path: Vec<PathBuf>,
    /// The characters of an output shown whole; past them, a preview and the file.
    max_output_chars: usize,
    /// What an output file may weigh before the command is stopped.
    cap: OutputCap,
    /// Compares the files before and after a command (`bashEditDiffEnabled`).
    edits: Option<EditWatch>,
    /// The memory cgroup every command joins (`CLAUDE_CODE_TOOL_MEMORY_LIMIT`).
    memory: Option<Arc<MemoryCap>>,
    /// `shell_environment_policy`, from the user's settings.
    env_policy: Option<Arc<EnvPolicy>>,
}

impl Bash {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            dirs: Arc::new(WorkingDirs::new(cwd)),
            sandbox: None,
            shells: None,
            next: Arc::new(AtomicUsize::new(1)),
            env_file: None,
            path: Vec::new(),
            max_output_chars: DEFAULT_OUTPUT_CHARS,
            cap: OutputCap::default(),
            edits: None,
            memory: None,
            env_policy: None,
        }
    }

    /// Keeps the working directory of each session in `dirs`, which the permissions read too.
    pub fn with_dirs(self, dirs: Arc<WorkingDirs>) -> Self {
        Self { dirs, ..self }
    }

    /// Sources `path` before each command, as Claude Code does with `CLAUDE_ENV_FILE`.
    pub fn with_env_file(self, path: PathBuf) -> Self {
        Self {
            env_file: Some(path),
            ..self
        }
    }

    /// Filters the environment of each command (`shell_environment_policy`).
    pub fn with_env_policy(self, policy: EnvPolicy) -> Self {
        Self {
            env_policy: Some(Arc::new(policy)),
            ..self
        }
    }

    /// Adds `dirs` at the end of the `PATH` of each command, as Claude Code adds the `bin`
    /// folders of the plugins.
    pub fn with_path(self, dirs: Vec<PathBuf>) -> Self {
        Self { path: dirs, ..self }
    }

    /// Shows outputs of up to `chars` characters whole (`bashOutputMaxChars`), at most
    /// [`MAX_OUTPUT_CHARS`].
    pub fn with_max_output_chars(self, chars: usize) -> Self {
        Self {
            max_output_chars: chars.clamp(MIN_OUTPUT_CHARS, MAX_OUTPUT_CHARS),
            ..self
        }
    }

    /// Stops a command once its output file weighs `bytes`, in place of 1 GB.
    pub fn with_max_file_bytes(self, bytes: u64) -> Self {
        Self {
            cap: OutputCap::new(bytes),
            ..self
        }
    }

    /// Reports which files a command in the foreground changed, compared in `repo`, as Claude
    /// Code does with `bashEditDiffEnabled`: for the host and the hooks, never for the model.
    pub fn with_edit_diff(self, repo: ShadowRepo) -> Self {
        Self {
            edits: Some(EditWatch::new(repo)),
            ..self
        }
    }

    /// Every command, in the foreground, in the background or a monitor's, joins `cap` before
    /// it runs: they share its memory.
    pub fn with_memory_cap(self, cap: Arc<MemoryCap>) -> Self {
        Self {
            memory: Some(cap),
            ..self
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

    /// The script `bash -c` runs: stderr merged into stdout inside the shell when `merged`,
    /// which keeps both streams in emission order; the session's environment file; the session's
    /// directory, which the sandbox does not start in; and, at exit, where the shell ended.
    fn script(
        &self,
        command: &str,
        cwd: &Path,
        marker: Option<&CwdMarker>,
        merged: bool,
    ) -> String {
        let mut script = String::from(if merged { "exec 2>&1\n" } else { "" });
        if let Some(marker) = marker {
            script.push_str(&marker.trap());
        }
        if !self.path.is_empty() {
            let dirs = self.path.iter().map(|dir| quote(dir)).collect::<Vec<_>>();
            script.push_str(&format!("export PATH=\"$PATH\":{}\n", dirs.join(":")));
        }
        if let Some(env_file) = &self.env_file {
            script.push_str(&format!(
                "[ -f {0} ] && . {0} >/dev/null\n",
                quote(env_file)
            ));
        }
        script.push_str(&format!("cd -- {} || exit 1\n", quote(cwd)));
        script.push_str(command);
        script
    }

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

    /// The command's output, read back from its file. Within the limit, the text, and the file is removed; over it, the head and the tail
    /// around a note that gives the path.
    async fn report(&self, path: &Path) -> std::io::Result<String> {
        report(path, self.max_output_chars).await
    }

    /// The process that runs `script` of `session` in `cwd`: in the sandbox, when there is one
    /// and the call is `sandboxed`, with the run to finish once it is over and the sandbox to
    /// keep alive until then. A session in a worktree writes there, not where it was launched.
    async fn prepare(
        &self,
        script: &str,
        cwd: &Path,
        session: &str,
        sandboxed: bool,
        hosts: Vec<String>,
    ) -> Result<(Command, Option<tmrw_sandbox::Run>, Option<Arc<Sandbox>>), String> {
        let sandbox = self.sandbox.as_ref().filter(|_| sandboxed);
        let (mut command, run) = match sandbox {
            Some(sandbox) => {
                let worktree = self.dirs.sandbox_place(session);
                let (command, run) = sandbox
                    .wrap_with(script, worktree.as_ref(), hosts)
                    .await
                    .map_err(|err| format!("Failed to start the sandbox: {err}"))?;
                (command, Some(run))
            }
            None => {
                let mut command = Command::new("bash");
                command.arg("-c").arg(script);
                (command, None)
            }
        };
        command.current_dir(cwd);
        // `CLAUDECODE=1`, as Claude Code sets it: a command knows it runs under an agent (a
        // plugin's install command, for one, is then accepted only at the person's terminal).
        command.env("CLAUDECODE", "1");
        // `CLAUDE_EFFORT`: the effort the model works at, as the commands of Claude Code read it.
        if let Some(effort) = CALLER.try_with(|caller| caller.effort).ok().flatten() {
            command.env("CLAUDE_EFFORT", effort.as_str());
        }
        // `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` withholds the credentials of tmrw's environment.
        EnvScrub::process().apply(&mut command);
        if let Some(policy) = &self.env_policy {
            policy.apply(&mut command);
        }
        let command = match &self.memory {
            Some(cap) => cap.confine(command),
            None => command,
        };
        Ok((command, run, sandbox.cloned()))
    }

    /// The process of a monitor of the calling session: `command` in the session's directory,
    /// which it does not move, always in the sandbox when there is one, with its stderr apart
    /// from its stdout. The returned guard finishes the sandbox run once dropped
    /// after the process, and returns what the proxy refused.
    pub(crate) async fn watcher(
        &self,
        command: &str,
        hosts: Vec<String>,
    ) -> Result<(Command, SandboxRun), String> {
        let session = CALLER
            .try_with(|caller| caller.session.clone())
            .unwrap_or_default();
        let (cwd, _) = self.dirs.current_or_reset(&session);
        let script = self.script(command, &cwd, None, false);
        let (command, run, sandbox) = self.prepare(&script, &cwd, &session, true, hosts).await?;
        Ok((
            command,
            SandboxRun {
                run,
                _sandbox: sandbox,
            },
        ))
    }
}

/// The sandbox of a command that runs on after its call: kept alive until [`Self::finish`].
pub(crate) struct SandboxRun {
    run: Option<tmrw_sandbox::Run>,
    _sandbox: Option<Arc<Sandbox>>,
}

impl SandboxRun {
    /// The connections the proxy refused while the command ran.
    pub(crate) fn finish(self) -> Vec<tmrw_sandbox::Blocked> {
        finish(self.run)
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
    #[serde(default)]
    allowed_domains: Vec<String>,
}

impl Tool for Bash {
    fn spec(&self) -> ToolSpec {
        let mut spec = ToolSpec {
            defer_loading: false,
            name: "Bash".into(),
            description: format!(
                "Executes a bash command in the session's working directory and returns its \
                 combined stdout and stderr. Commands time out after 120000 ms by default \
                 (600000 ms at most). Output beyond {} characters is written to a file: you get \
                 a preview and the path, and can Read or Grep that file.",
                self.max_output_chars
            ),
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
            spec.input_schema["properties"]["allowed_domains"] = allowed_domains_property();
        }
        spec
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let input = parse_input::<Input>("Bash", input)?;
            let session = CALLER
                .try_with(|caller| caller.session.clone())
                .unwrap_or_default();
            let (cwd, moved) = self.dirs.current_or_reset(&session);
            // The shell says where it ended, for the next command to start there. A command in
            // the background does not move the session.
            // Without shells (background tasks off), a call that asks for it runs in the foreground.
            let background = input.run_in_background && self.shells.is_some();
            let marker = (!background).then(CwdMarker::new);
            let script = self.script(&input.command, &cwd, marker.as_ref(), true);
            let sandboxed = input.dangerously_disable_sandbox != Some(true);
            let (command, run, sandbox) = self
                .prepare(
                    &script,
                    &cwd,
                    &session,
                    sandboxed,
                    input.allowed_domains.clone(),
                )
                .await?;
            if background {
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
                let started = shells.start(command, &input.command, limit, move || {
                    let _sandbox = sandbox;
                    let blocked = finish(run);
                    (!blocked.is_empty()).then(|| tmrw_sandbox::blocked_note(&blocked))
                })?;
                let mut text = format!(
                    "Command running in background with ID: {}. Output is being written to: {}\n\
                     Read that file to follow it: a last line `[Command exited with code N]` \
                     tells that it is over. Stop it with TaskStop.",
                    started.id,
                    started.output.display()
                );
                if changes_dir(&input.command) {
                    text.push_str(&format!("\nSession cwd remains {}", cwd.display()));
                }
                return Ok(text);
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
            let mut command = command;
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
            let ended = tokio::time::timeout(Duration::from_millis(timeout), async {
                tokio::select! {
                    status = child.wait() => Some(status),
                    () = self.cap.exceeded(&path) => None,
                    () = crate::progress::tail(&path) => None,
                }
            })
            .await;
            let blocked = finish(run);
            let status = match ended {
                Ok(Some(status)) => status,
                Ok(None) => {
                    drop(group);
                    let _ = child.wait().await;
                    let mut note = self.cap.cut(&path).await;
                    if !blocked.is_empty() {
                        note = format!("{}\n{note}", tmrw_sandbox::blocked_note(&blocked));
                    }
                    let text = self
                        .report(&path)
                        .await
                        .map_err(|err| format!("Cannot read the output of the command: {err}"))?;
                    return Err(format!("{text}\n{note}"));
                }
                Err(_) => {
                    drop(group);
                    let _ = child.wait().await;
                    let _ = tokio::fs::remove_file(&path).await;
                    return Err(format!(
                        "Command timed out after {timeout} ms and was killed"
                    ));
                }
            };
            // Over: what it left running in the background (`cmd &`) is the user's to keep.
            group.0 = 0;
            let status = status.map_err(|err| format!("Failed to run command: {err}"))?;
            let ended = match &marker {
                Some(marker) => marker.take(&path).await,
                None => None,
            };

            let mut text = self
                .report(&path)
                .await
                .map_err(|err| format!("Cannot read the output of the command: {err}"))?;
            if !blocked.is_empty() {
                text = format!("{text}\n{}", tmrw_sandbox::blocked_note(&blocked));
            }
            let settled = ended.and_then(|ended| self.dirs.settle(&session, &cwd, &ended));
            for note in [moved, settled].into_iter().flatten() {
                text = format!("{text}\n{note}");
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

    /// The call, and the files a command in the foreground changed when the diff is on.
    fn call_reported(&self, input: Value) -> ReportedCall<'_> {
        if self.edits.is_none() {
            return ReportedCall::plain(self.call_content(input));
        }
        ReportedCall::reported(Box::pin(async move {
            let background =
                self.shells.is_some() && input.get("run_in_background") == Some(&Value::Bool(true));
            let watch = match self.edits.as_ref().filter(|_| !background) {
                Some(watch) => watch.before().await.map(|before| (watch, before)),
                None => None,
            };
            let result = self.call(input).await;
            let edits = match watch {
                Some((watch, before)) => watch.since(before).await,
                None => None,
            };
            Reported::new(result.map(ToolContent::from).map_err(Failure::from)).with_edits(edits)
        }))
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

async fn report(path: &Path, max_chars: usize) -> std::io::Result<String> {
    let len = tokio::fs::metadata(path).await?.len();
    let (head, tail, size) = if len <= WHOLE_BYTES.max(max_chars as u64 * 4) {
        let text = clean(&tokio::fs::read(path).await?);
        let total = text.chars().count();
        if total <= max_chars {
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
        "{head}\n\n[Output is {size}, over the {max_chars} limit: only the first and last \
         {PREVIEW_CHARS} characters are shown. The full output is saved in {}. Read it with Read \
         (offset and limit) or search it with Grep instead of running the command again.]\n\n{tail}",
        path.display()
    ))
}

fn clean(raw: &[u8]) -> String {
    String::from_utf8_lossy(&strip_ansi_escapes::strip(raw)).into_owned()
}

/// `path` quoted for the shell.
fn quote(path: &Path) -> String {
    quote_text(&path.to_string_lossy())
}

fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Whether `command` holds a `cd`, which a command in the background does not carry over.
fn changes_dir(command: &str) -> bool {
    command
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '(' | ')'))
        .any(|word| word == "cd")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_quoted_for_the_shell() {
        assert_eq!(quote(Path::new("/a b/it's")), "'/a b/it'\\''s'");
    }

    #[tokio::test]
    async fn with_the_edit_diff_a_command_reports_the_files_it_changed() {
        let (project, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let root = project.path().canonicalize().unwrap();
        std::fs::write(root.join("kept.txt"), "same\n").unwrap();
        let bash = Bash::new(root.clone())
            .with_edit_diff(ShadowRepo::new(data.path().join("shadow"), root.clone()));

        let reported = bash
            .call_reported(json!({ "command": "echo new > made.txt && rm kept.txt" }))
            .await;
        assert!(reported.result().is_ok());
        let edits = reported.edits().expect("the command changed files");
        let files = edits
            .files()
            .iter()
            .map(|file| (file.path().to_owned(), file.created(), file.deleted()))
            .collect::<Vec<_>>();
        let path = |name: &str| root.join(name).display().to_string();
        assert_eq!(
            files,
            [
                (path("kept.txt"), false, true),
                (path("made.txt"), true, false)
            ]
        );

        let unchanged = bash.call_reported(json!({ "command": "true" })).await;
        assert!(unchanged.edits().is_none(), "nothing changed");
        assert!(
            Bash::new(root.clone())
                .call_reported(json!({ "command": "echo x > other.txt" }))
                .await
                .edits()
                .is_none(),
            "off unless asked for"
        );
    }

    #[test]
    fn a_background_command_with_a_cd_is_told_apart() {
        assert!(changes_dir("cd sub && make"));
        assert!(changes_dir("(cd sub; make)"));
        assert!(!changes_dir("make cdrom"));
    }
}
