use std::path::PathBuf;
use std::process::Command;

use super::TaskRun;

/// Results of `claude -p`, kept per `claude --version`, model and turn limit: a version already
/// measured is not run again. `tmrw` is never cached, it changes with every commit.
pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    /// `None` when the version of `claude` cannot be read: nothing is then cached.
    pub fn open(
        root: &std::path::Path,
        claude_bin: &str,
        model: Option<&str>,
        max_turns: Option<u32>,
    ) -> Option<(Self, String)> {
        let output = Command::new(claude_bin).arg("--version").output().ok()?;
        let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !output.status.success() || version.is_empty() {
            return None;
        }
        let key = format!(
            "{version}__{}__{}",
            model.unwrap_or("default-model"),
            max_turns.map_or("no-turn-limit".into(), |turns| format!("turns-{turns}"))
        );
        let key = key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>();
        Some((
            Self {
                dir: root.join("claude").join(key),
            },
            version,
        ))
    }

    pub fn get(&self, task: &str) -> Option<TaskRun> {
        let text = std::fs::read_to_string(self.path(task)).ok()?;
        let mut run = serde_json::from_str::<TaskRun>(&text).ok()?;
        run.cached = true;
        Some(run)
    }

    /// Only finished runs are worth keeping: an error is the bench's or the network's, not a
    /// measure of the version.
    pub fn put(&self, run: &TaskRun) -> Result<(), String> {
        if run.error.is_some() || run.metrics.is_none() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.dir).map_err(|error| error.to_string())?;
        let text = serde_json::to_string_pretty(run).map_err(|error| error.to_string())?;
        std::fs::write(self.path(&run.task), text).map_err(|error| error.to_string())
    }

    fn path(&self, task: &str) -> PathBuf {
        self.dir.join(format!("{task}.json"))
    }
}
