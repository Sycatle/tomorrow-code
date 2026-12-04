//! `--teammate-mode` and `teammateMode`: where the teammates of an agent team show. `tmux` gives
//! each its own pane, attached to its session and closed with the team; `in-process` keeps them
//! inside the session; `auto` is `tmux` when already inside tmux, as in Claude Code.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};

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

/// The watcher of the teammates of a session: a pane each in `tmux` mode (the flag, else the
/// user's `teammateMode`, `auto` being tmux inside tmux); `None` in process.
pub fn watcher(
    flag: Option<TeammateMode>,
    vars: &HashMap<String, String>,
    journal: &Path,
) -> Option<Arc<dyn tmrw_tools::TeammateWatcher>> {
    let var = |name: &str| vars.get(name).filter(|value| !value.is_empty());
    let setting = || {
        let dir = var("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|home| Path::new(home).join(".claude")))?;
        let text = std::fs::read_to_string(dir.join("settings.json")).ok()?;
        let settings: serde_json::Value = serde_json::from_str(&text).ok()?;
        TeammateMode::parse(settings["teammateMode"].as_str()?)
    };
    let mode = flag.or_else(setting).unwrap_or(TeammateMode::Auto);
    if mode.resolve(var("TMUX").is_some()) != TeammateMode::Tmux {
        return None;
    }
    Some(Arc::new(PaneWatcher {
        panes: Mutex::new(TmuxPanes::default()),
        exe: std::env::current_exe().ok()?,
        journal: journal.to_path_buf(),
    }))
}

/// Opens a pane per teammate, which follows its transcript in the journal
/// (`tmrw teammate-pane`); the panes close with the session.
struct PaneWatcher {
    panes: Mutex<TmuxPanes>,
    exe: PathBuf,
    journal: PathBuf,
}

impl tmrw_tools::TeammateWatcher for PaneWatcher {
    fn joined(&self, name: &str, agent_id: &str) {
        let command = follow_command(&self.exe, &self.journal, agent_id);
        let opened = self
            .panes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .open(name, &command);
        if let Err(error) = opened {
            tracing::warn!("no tmux pane for teammate {name}: {error}");
        }
    }
}

/// The shell command of a teammate's pane.
fn follow_command(exe: &Path, journal: &Path, agent_id: &str) -> String {
    let quote = |text: &str| format!("'{}'", text.replace('\'', "'\\''"));
    format!(
        "{} teammate-pane --journal {} {}",
        quote(&exe.display().to_string()),
        quote(&journal.display().to_string()),
        quote(agent_id)
    )
}

/// `tmrw teammate-pane`: prints the transcript of the agent `agent_id` as the journal records
/// it, then each new line, until the pane closes.
pub fn follow(journal: &Path, agent_id: &str, out: &mut dyn std::io::Write) -> std::io::Result<()> {
    let mut shown = 0;
    loop {
        let messages = tmrw_store::Journal::open(journal)
            .and_then(|journal| journal.messages(agent_id))
            .unwrap_or_default();
        let lines = tmrw_core::agent_lines(&messages);
        for line in lines.iter().skip(shown) {
            writeln!(out, "{} {}", marker(&line.role), line.text)?;
        }
        shown = shown.max(lines.len());
        out.flush()?;
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

fn marker(role: &str) -> &'static str {
    match role {
        "assistant" => "⏺",
        "tool" => "  ⎿",
        _ => ">",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmux_is_chosen_by_the_flag_or_inside_tmux_only() {
        let journal = Path::new("/j.db");
        let none = HashMap::new();
        assert!(watcher(Some(TeammateMode::InProcess), &none, journal).is_none());
        assert!(watcher(None, &none, journal).is_none());
        let inside = HashMap::from([("TMUX".to_owned(), "/tmp/tmux-1/default,1,0".to_owned())]);
        assert!(watcher(None, &inside, journal).is_some());
        assert!(watcher(Some(TeammateMode::Tmux), &none, journal).is_some());
    }

    #[test]
    fn the_pane_follows_the_teammate_with_its_paths_quoted() {
        assert_eq!(
            follow_command(Path::new("/bin/tmrw"), Path::new("/d/it's.db"), "a1"),
            "'/bin/tmrw' teammate-pane --journal '/d/it'\\''s.db' 'a1'"
        );
    }
}
