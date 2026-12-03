//! `tmrw worker <host> <prompt>` runs a long mission or a heavy build on the daemon of another
//! host: the code of this directory goes over the SSH bridge, the session starts there in a
//! background worker, and the command returns.

use std::io::Write;

use clap::Args;
use serde_json::json;
use tmrw_config::Dirs;

use crate::daemon::jobs::Launch;
use crate::daemon::protocol::{JOB_SPAWN, TELEPORT_CODE_IMPORT};
use crate::daemon::{DaemonPaths, teleport};

#[derive(Debug, Args)]
pub struct WorkerArgs {
    /// The host as `ssh` names it (see `tmrw remote add`)
    pub host: String,
    /// The mission the remote session starts with
    pub prompt: String,
    /// The name of the remote session
    #[arg(long)]
    pub name: Option<String>,
}

impl WorkerArgs {
    /// Starts the worker; returns the exit code.
    pub async fn run(&self, dirs: &Dirs, out: &mut impl Write, err: &mut impl Write) -> i32 {
        match self.start(dirs).await {
            Ok(line) => {
                let _ = writeln!(out, "{line}");
                0
            }
            Err(message) => {
                let _ = writeln!(err, "Error: {message}");
                1
            }
        }
    }

    async fn start(&self, dirs: &Dirs) -> Result<String, String> {
        let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
        let code = teleport::export_code(&cwd, &json!(null))
            .await
            .map_err(|error| error.message)?;
        let paths = DaemonPaths::from_dirs(dirs, None).over(dirs, Some(&self.host));
        let mut client = paths.connect().await.map_err(|error| error.to_string())?;
        let id = crate::session::uuid();
        let landed = client
            .call(TELEPORT_CODE_IMPORT, json!({"code": code, "name": id}))
            .await
            .map_err(|error| error.to_string())?;
        // The host knows its own binary and environment.
        let launch = Launch {
            id: id.clone(),
            name: self.name.clone(),
            cwd: landed["cwd"].as_str().unwrap_or_default().into(),
            exe: std::path::PathBuf::new(),
            args: vec!["--worktree".to_owned()],
            prompt: Some(self.prompt.clone()),
            env: Vec::new(),
            resume_from: None,
        };
        client
            .call(JOB_SPAWN, json!(launch))
            .await
            .map_err(|error| error.to_string())?;
        let short: String = id.chars().take(8).collect();
        Ok(format!(
            "Started {short} on {host}.\n  tmrw agents --remote {host}   follow it\n  tmrw attach {host}            open it",
            host = self.host
        ))
    }
}
