//! `tmrw trigger`: fires a webhook trigger of `.tmrw/triggers.json` on the daemon of this machine
//! (the same call the HTTP POST of `tmrw web` makes), with the token of the trigger.

use std::io::Write;
use std::path::Path;

use clap::Args;
use serde_json::json;
use tmrw_config::Dirs;

use crate::daemon::{DaemonPaths, protocol};

#[derive(Args, Debug)]
pub struct TriggerArgs {
    /// Id of the trigger
    id: String,
    /// Token of the trigger
    #[arg(long)]
    token: String,
    /// Payload the routine receives with its prompt
    #[arg(long)]
    payload: Option<String>,
    /// Project whose triggers hold the id (default: the current folder)
    #[arg(long)]
    project: Option<std::path::PathBuf>,
}

impl TriggerArgs {
    /// Returns the exit code.
    pub async fn run(&self, dirs: &Dirs, cwd: &Path, err: &mut dyn Write) -> i32 {
        let root = self.project.as_deref().unwrap_or(cwd);
        let params = json!({
            "root": root.to_string_lossy(),
            "id": self.id,
            "token": self.token,
            "payload": self.payload,
        });
        let paths = DaemonPaths::from_dirs(dirs, None);
        let sent = match paths.connect().await {
            Ok(mut client) => client.call(protocol::TRIGGER_FIRE, params).await,
            Err(error) => Err(error),
        };
        match sent {
            Ok(_) => 0,
            Err(error) => {
                let _ = writeln!(err, "tmrw trigger: {error}");
                1
            }
        }
    }
}
