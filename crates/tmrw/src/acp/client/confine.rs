//! The process of an executor runs inside the sandbox of tmrw, whatever speaks to it.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use tmrw_sandbox::{Run, Sandbox, Worktree};
use tokio::process::{Child, Command};

pub struct Confine {
    sandbox: Option<Arc<Sandbox>>,
    cwd: PathBuf,
    worktree: Option<Worktree>,
}

/// A started process, with what the sandbox keeps of its run.
pub struct Started {
    pub child: Child,
    _run: Option<Run>,
}

impl Confine {
    pub fn new(sandbox: Option<Arc<Sandbox>>, cwd: PathBuf, worktree: Option<Worktree>) -> Self {
        Self {
            sandbox,
            cwd,
            worktree,
        }
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Starts `program` with piped stdin and stdout, in the working directory of the session.
    pub async fn start(
        &self,
        program: &str,
        args: &[String],
        env: &[(String, String)],
    ) -> std::io::Result<Started> {
        let (mut command, run) = match &self.sandbox {
            Some(sandbox) => {
                let script = script(&self.cwd, program, args, env);
                let (command, run) = sandbox.wrap_in(&script, self.worktree.as_ref()).await?;
                (command, Some(run))
            }
            None => {
                let mut command = Command::new(program);
                command
                    .args(args)
                    .envs(env.iter().cloned())
                    .current_dir(&self.cwd)
                    .kill_on_drop(true);
                (command, None)
            }
        };
        let child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Started { child, _run: run })
    }
}

fn script(cwd: &Path, program: &str, args: &[String], env: &[(String, String)]) -> String {
    let mut script = format!("cd {} && ", quote(&cwd.to_string_lossy()));
    for (name, value) in env {
        script.push_str(&format!("export {name}={}; ", quote(value)));
    }
    script.push_str("exec ");
    script.push_str(&quote(program));
    for arg in args {
        script.push(' ');
        script.push_str(&quote(arg));
    }
    script
}

fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}
