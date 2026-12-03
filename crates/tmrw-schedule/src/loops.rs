//! The prompts of an autonomous `/loop`: a sentinel kept as the prompt of a job, expanded when it
//! fires into the loop's instructions the first time and a short reminder after, as Claude Code
//! 2.1.330 does. `loop.md` (in the project's `.claude/`, else in the user's) holds the tasks of
//! a `/loop` given no prompt.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// The prompt of a recurring autonomous loop (`CronCreate`).
pub const AUTONOMOUS: &str = "<<autonomous-loop>>";
/// The prompt of a self-paced autonomous loop (`ScheduleWakeup`).
pub const AUTONOMOUS_DYNAMIC: &str = "<<autonomous-loop-dynamic>>";
/// The prompt of a recurring loop over `loop.md`.
pub const LOOP_FILE: &str = "<<loop.md>>";
/// The prompt of a self-paced loop over `loop.md`.
pub const LOOP_FILE_DYNAMIC: &str = "<<loop.md-dynamic>>";

/// The instructions of an autonomous check.
pub const PREAMBLE: &str = include_str!("loop_preamble.md");

/// The bytes of `loop.md` kept; the rest is cut with a warning.
const LOOP_FILE_BYTES: usize = 25_000;

const MONITOR: &str = "Monitor";
const WAKEUP: &str = "ScheduleWakeup";

/// `loop.md` as read: where it is and what it says, cut if too long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopFile {
    path: PathBuf,
    content: String,
}

impl LoopFile {
    /// The tasks of `<project>/.claude/loop.md`, else of `<user>/loop.md`; `None` when neither
    /// says anything.
    pub fn find(project: &Path, user: Option<&Path>) -> Option<Self> {
        Self::read(&project.join(".claude").join("loop.md"))
            .or_else(|| user.and_then(|dir| Self::read(&dir.join("loop.md"))))
    }

    fn read(path: &Path) -> Option<Self> {
        let mut bytes = Vec::new();
        fs::File::open(path)
            .ok()?
            .take((LOOP_FILE_BYTES as u64 + 1) * 3)
            .read_to_end(&mut bytes)
            .ok()?;
        let cut_short = bytes.len() >= (LOOP_FILE_BYTES + 1) * 3;
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            content: truncated(text, cut_short),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn content(&self) -> &str {
        &self.content
    }
}

fn truncated(text: &str, cut_short: bool) -> String {
    if text.len() <= LOOP_FILE_BYTES && !cut_short {
        return text.to_owned();
    }
    let mut end = LOOP_FILE_BYTES.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let end = match text[..end].rfind('\n') {
        Some(line) if line > 0 => line,
        _ => end,
    };
    format!(
        "{}\n> WARNING: loop.md was truncated to {LOOP_FILE_BYTES} bytes. Keep the task list concise.",
        &text[..end]
    )
}

/// What the loop already told the model: the long instructions go once, then a reminder.
#[derive(Debug, Default)]
pub struct LoopTicks {
    preamble_delivered: bool,
    last_loop_file: Option<String>,
}

/// The marker of [`LoopTicks::last_loop_file`] when the preamble stood in for a missing file.
const PREAMBLE_MARK: &str = "__autonomous_preamble__";

impl LoopTicks {
    /// Whether `prompt` is one of the loop sentinels.
    pub fn is_sentinel(prompt: &str) -> bool {
        matches!(
            prompt,
            AUTONOMOUS | AUTONOMOUS_DYNAMIC | LOOP_FILE | LOOP_FILE_DYNAMIC
        )
    }

    /// What the model reads when a job whose prompt is `prompt` fires: a sentinel expanded, any
    /// other prompt as it is.
    pub fn expand(&mut self, prompt: &str, project: &Path, user: Option<&Path>) -> String {
        match prompt {
            AUTONOMOUS | AUTONOMOUS_DYNAMIC => {
                let tick = match prompt {
                    AUTONOMOUS_DYNAMIC => dynamic_tick(),
                    _ => cron_tick(),
                };
                if self.preamble_delivered || self.last_loop_file.is_some() {
                    return tick;
                }
                self.preamble_delivered = true;
                format!("{}\n{tick}", PREAMBLE.trim_end())
            }
            LOOP_FILE | LOOP_FILE_DYNAMIC => {
                self.loop_file(prompt == LOOP_FILE_DYNAMIC, LoopFile::find(project, user))
            }
            prompt => prompt.to_owned(),
        }
    }

    fn loop_file(&mut self, dynamic: bool, file: Option<LoopFile>) -> String {
        if let Some(file) = file {
            let reminder = match dynamic {
                true => file_dynamic_tick(),
                false => file_cron_tick(),
            };
            if self.last_loop_file.as_deref() == Some(file.content()) {
                return reminder;
            }
            self.last_loop_file = Some(file.content().to_owned());
            return format!(
                "# /loop tick \u{2014} tasks from {}\nThe user configured a loop-tasks file. Work through the tasks defined below; these are the instructions for this tick and every subsequent tick (the reminder on later fires refers back to this message).\n{}\n{reminder}",
                file.path().display(),
                file.content()
            );
        }
        let tick = match dynamic {
            true => file_absent_tick(),
            false => cron_tick(),
        };
        if self.last_loop_file.as_deref() == Some(PREAMBLE_MARK) || self.preamble_delivered {
            return tick;
        }
        self.last_loop_file = Some(PREAMBLE_MARK.to_owned());
        self.preamble_delivered = true;
        format!("{}\n{tick}", PREAMBLE.trim_end())
    }
}

/// The label a person sees for a loop prompt.
pub fn label(prompt: &str) -> &str {
    match prompt {
        LOOP_FILE | LOOP_FILE_DYNAMIC => "/loop (loop.md)",
        AUTONOMOUS | AUTONOMOUS_DYNAMIC => "/loop",
        prompt => prompt,
    }
}

fn rearm() -> String {
    format!(
        "\nIf a {MONITOR} is armed (check TaskList), keep `delaySeconds` at 1200\u{2013}1800s \u{2014} the {MONITOR} is the wake signal and this is only the fallback heartbeat. If you were woken by a `<task-notification>`, handle the event before deciding whether to re-arm. After re-arming, write a brief status update for this tick. This must be ordinary visible response text \u{2014} the user cannot see your thinking/reasoning, so an update written only there is invisible to them. Make it the last thing in the turn, then end the turn. To stop the loop, call {WAKEUP} with `stop: true` and TaskStop the monitor (use TaskList to find its task ID if no longer in context)."
    )
}

fn cron_tick() -> String {
    format!(
        "# Autonomous loop tick\nRun the autonomous check using the loop instructions established earlier in this conversation. If you cannot find them, treat this as a no-op tick. The recurring cron will fire the next tick automatically \u{2014} do not call {WAKEUP} from this tick."
    )
}

fn dynamic_tick() -> String {
    format!(
        "# Autonomous loop tick (dynamic pacing)\nRun the autonomous check using the loop instructions established earlier in this conversation. If you cannot find them, treat this as a no-op tick.\nYou scheduled this tick via the {WAKEUP} tool (not a recurring cron). To keep the loop alive, call {WAKEUP} again this turn with `prompt` set to the literal sentinel `{AUTONOMOUS_DYNAMIC}` and `noop` set to `true` if this tick changed nothing (or `false` if it did) \u{2014} otherwise the loop ends after this tick.{}",
        rearm()
    )
}

fn file_cron_tick() -> String {
    format!(
        "# /loop tick \u{2014} loop.md tasks\nWork the tasks from the loop.md contents established earlier in this conversation. If you cannot find them, treat this as a no-op tick. The recurring cron will fire the next tick automatically \u{2014} do not call {WAKEUP} from this tick."
    )
}

fn file_dynamic_tick() -> String {
    format!(
        "# /loop tick \u{2014} loop.md tasks (dynamic pacing)\nWork the tasks from the loop.md contents established earlier in this conversation. If you cannot find them, treat this as a no-op tick.\nYou scheduled this tick via the {WAKEUP} tool (not a recurring cron). To keep the loop alive, call {WAKEUP} again this turn with `prompt` set to the literal sentinel `{LOOP_FILE_DYNAMIC}` and `noop` set to `true` if this tick changed nothing (or `false` if it did) \u{2014} otherwise the loop ends after this tick.{}",
        rearm()
    )
}

fn file_absent_tick() -> String {
    format!(
        "# /loop tick \u{2014} loop.md absent (dynamic pacing)\nloop.md is not currently present. Run the autonomous check using the loop instructions established earlier in this conversation.\nYou scheduled this tick via the {WAKEUP} tool (not a recurring cron). To keep the loop alive \u{2014} and to pick up loop.md if it is recreated \u{2014} call {WAKEUP} again this turn with `prompt` set to the literal sentinel `{LOOP_FILE_DYNAMIC}` and `noop` set to `true` if this tick changed nothing (or `false` if it did) \u{2014} otherwise the loop ends after this tick.{}",
        rearm()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preamble_goes_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut ticks = LoopTicks::default();
        let first = ticks.expand(AUTONOMOUS, dir.path(), None);
        assert!(first.starts_with("# Autonomous loop check"));
        let second = ticks.expand(AUTONOMOUS, dir.path(), None);
        assert!(second.starts_with("# Autonomous loop tick"));
        assert_eq!(ticks.expand("check CI", dir.path(), None), "check CI");
    }

    #[test]
    fn a_long_loop_file_is_cut_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".claude")).unwrap();
        let long = "- task\n".repeat(5_000);
        fs::write(dir.path().join(".claude/loop.md"), long).unwrap();
        let file = LoopFile::find(dir.path(), None).unwrap();
        assert!(file.content().ends_with("Keep the task list concise."));
        assert!(file.content().len() < 25_200);
    }
}
