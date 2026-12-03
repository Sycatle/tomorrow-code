//! `--teammate-mode` and `teammateMode`: where the teammates of an agent team show. `tmux` gives
//! each its own pane, attached to its session and closed with the team; `in-process` keeps them
//! inside the session; `auto` is `tmux` when already inside tmux, as in Claude Code.

use std::process::Command;

use clap::ValueEnum;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub enum TeammateMode {
    Auto,
    Tmux,
    InProcess,
}

impl TeammateMode {
    /// `auto` resolved: tmux when `inside_tmux`.
    pub fn resolve(self, inside_tmux: bool) -> Self {
        match self {
            Self::Auto if inside_tmux => Self::Tmux,
            Self::Auto => Self::InProcess,
            other => other,
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::from_str(name, true).ok()
    }
}

/// The panes of the teammates of one tmux server: the one the shell is in, or a dedicated one
/// (`-L socket`, for tests).
#[derive(Debug, Default, Clone)]
pub struct TmuxPanes {
    socket: Option<String>,
    opened: Vec<String>,
}

impl TmuxPanes {
    pub fn on_socket(socket: impl Into<String>) -> Self {
        Self {
            socket: Some(socket.into()),
            opened: Vec::new(),
        }
    }

    fn tmux(&self) -> Command {
        let mut command = Command::new("tmux");
        if let Some(socket) = &self.socket {
            command.args(["-L", socket]);
        }
        command
    }

    /// A pane that runs `shell_command`, titled `title`, without taking the focus; its id.
    pub fn open(&mut self, title: &str, shell_command: &str) -> Result<String, String> {
        // The tmux server starts under the cap of the commands when the class is not left out; the
        // panes of the teammates are its children.
        let mut split = self.tmux();
        split.args([
            "split-window",
            "-d",
            "-P",
            "-F",
            "#{pane_id}",
            shell_command,
        ]);
        let out = tmrw_sandbox::MemoryCap::confined_std(tmrw_sandbox::ProcessClass::Tmux, split)
            .output()
            .map_err(|error| format!("tmux: {error}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
        }
        let pane = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let _ = self
            .tmux()
            .args(["select-pane", "-t", &pane, "-T", title])
            .status();
        let _ = self.tmux().args(["select-layout", "tiled"]).status();
        self.opened.push(pane.clone());
        Ok(pane)
    }

    /// Closes every pane this opened.
    pub fn close_all(&mut self) {
        let panes = std::mem::take(&mut self.opened);
        for pane in panes {
            let _ = self.tmux().args(["kill-pane", "-t", &pane]).status();
        }
    }
}

impl Drop for TmuxPanes {
    fn drop(&mut self) {
        self.close_all();
    }
}
