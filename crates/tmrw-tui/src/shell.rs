//! The `!` mode: a line that starts with `!` is a shell command the user runs themselves. The host
//! runs it with the same tool, permissions and sandbox as the model's own Bash calls; the screen
//! shows what came out and tells the model with the next prompt.

use std::fmt;

use futures::future::BoxFuture;

/// Most characters of a command's output the model is told about.
const NOTE_LIMIT: usize = 20_000;

/// What a command printed, and whether it went well.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellOutput {
    /// The command ran and exited with success.
    pub ok: bool,
    /// Its output, or why it did not run (refused by a rule, the sandbox, a timeout).
    pub text: String,
}

/// What the screen asks of the host to run a command typed after `!`.
pub trait Shell: Send + Sync + fmt::Debug {
    /// Runs `command` in the project. The screen drops the future to interrupt it.
    fn run(&self, command: &str) -> BoxFuture<'static, ShellOutput>;
}

/// The command the user runs, from the moment they send it to the moment its output comes. One at
/// a time.
#[derive(Debug, Default)]
pub(crate) struct ShellRun {
    /// Sent, and the loop of the screen has not started it.
    to_start: Option<String>,
    /// Started, and its output has not come.
    running: Option<String>,
    /// The user interrupted it: the loop of the screen drops the task.
    abort: bool,
}

impl ShellRun {
    pub(crate) fn is_busy(&self) -> bool {
        self.running.is_some()
    }

    pub(crate) fn begin(&mut self, command: &str) {
        self.to_start = Some(command.to_owned());
        self.running = Some(command.to_owned());
    }

    /// The command to start, once.
    pub(crate) fn take_start(&mut self) -> Option<String> {
        self.to_start.take()
    }

    /// The output came: the command that ran, unless the user interrupted it before.
    pub(crate) fn finish(&mut self) -> Option<String> {
        self.running.take()
    }

    /// The user interrupts: the command that ran, if one did.
    pub(crate) fn interrupt(&mut self) -> Option<String> {
        let command = self.running.take()?;
        self.to_start = None;
        self.abort = true;
        Some(command)
    }

    /// Whether the task is to be dropped, once.
    pub(crate) fn take_abort(&mut self) -> bool {
        std::mem::take(&mut self.abort)
    }
}

/// What the model hears with the next prompt about a command the user ran.
pub(crate) fn note(command: &str, output: &ShellOutput) -> String {
    let status = if output.ok {
        "it succeeded"
    } else {
        "it failed"
    };
    let text = output.text.trim_end();
    if text.is_empty() {
        return format!("The user ran `{command}` in the shell: {status}, with no output.");
    }
    let kept: String = text.chars().take(NOTE_LIMIT).collect();
    let cut = if kept.len() < text.len() {
        "\n[output cut]"
    } else {
        ""
    };
    format!("The user ran `{command}` in the shell: {status}. Its output:\n{kept}{cut}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(ok: bool, text: &str) -> ShellOutput {
        ShellOutput {
            ok,
            text: text.into(),
        }
    }

    #[test]
    fn a_command_starts_once_and_finishes_once() {
        let mut run = ShellRun::default();
        assert!(!run.is_busy());

        run.begin("ls");

        assert!(run.is_busy());
        assert_eq!(run.take_start().as_deref(), Some("ls"));
        assert_eq!(run.take_start(), None);
        assert_eq!(run.finish().as_deref(), Some("ls"));
        assert_eq!(run.finish(), None);
        assert!(!run.is_busy());
    }

    #[test]
    fn interrupting_frees_the_run_and_asks_to_drop_the_task_once() {
        let mut run = ShellRun::default();
        run.begin("sleep 9");
        run.take_start();

        assert_eq!(run.interrupt().as_deref(), Some("sleep 9"));
        assert!(!run.is_busy());
        assert!(run.take_abort());
        assert!(!run.take_abort());
        assert_eq!(run.finish(), None, "the output that comes late is ignored");
        assert_eq!(run.interrupt(), None);
    }

    #[test]
    fn the_note_names_the_command_the_outcome_and_the_output() {
        assert_eq!(
            note("ls", &output(true, "a\nb\n")),
            "The user ran `ls` in the shell: it succeeded. Its output:\na\nb"
        );
        assert!(note("false", &output(false, "")).ends_with("it failed, with no output."));
    }

    #[test]
    fn a_long_output_is_cut_in_the_note() {
        let long = "x".repeat(NOTE_LIMIT + 5);

        let note = note("cat big", &output(true, &long));

        assert!(note.ends_with("\n[output cut]"));
        assert!(note.len() < NOTE_LIMIT + 200);
    }
}
