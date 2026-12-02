//! `e` in Ctrl+O: the file of the element under the cursor opens in the user's editor
//! (`$VISUAL`, then `$EDITOR`, then `vi`), at its line, while the screen lends it the terminal.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

/// A file, and where in it the editor opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    path: String,
    line: Line,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Line {
    At(u32),
    /// The first line that reads this, once trimmed: where an edit put its text.
    Holding(String),
    Top,
}

impl Place {
    /// The top of `path`.
    pub(crate) fn file(path: &str) -> Self {
        Self {
            path: path.to_owned(),
            line: Line::Top,
        }
    }

    /// The line of `path` that holds `text`, as the file reads when it opens; the top when no
    /// line does.
    pub(crate) fn holding(path: &str, text: &str) -> Self {
        let text = text.trim();
        Self {
            path: path.to_owned(),
            line: match text.is_empty() {
                true => Line::Top,
                false => Line::Holding(text.to_owned()),
            },
        }
    }

    /// `file:line`, or `file:line:column`, as test runs print where they failed.
    pub(crate) fn located(location: &str) -> Option<Self> {
        let mut parts = location.rsplitn(3, ':');
        let last = parts.next()?;
        let middle = parts.next()?;
        let (path, line) = match (parts.next(), middle.parse::<u32>()) {
            (Some(path), Ok(line)) if last.parse::<u32>().is_ok() => (path, line),
            _ => (middle, last.parse::<u32>().ok()?),
        };
        (!path.is_empty()).then(|| Self {
            path: path.to_owned(),
            line: Line::At(line),
        })
    }

    /// Where the file is, from the folder of the session.
    fn path(&self, cwd: &Path) -> PathBuf {
        cwd.join(&self.path)
    }

    /// The line the editor opens at; `None` for the top.
    fn line(&self, cwd: &Path) -> Option<u32> {
        match &self.line {
            Line::At(line) => Some(*line),
            Line::Top => None,
            Line::Holding(text) => {
                let content = std::fs::read_to_string(self.path(cwd)).ok()?;
                let found = content.lines().position(|line| line.trim() == text)?;
                u32::try_from(found + 1).ok()
            }
        }
    }
}

/// The editor of the user, as the environment names it: a program and the words that follow it,
/// run by the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Editor {
    command: String,
}

impl Editor {
    /// `$VISUAL`, then `$EDITOR`, the first one set; `vi` otherwise.
    pub(crate) fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let command = ["VISUAL", "EDITOR"]
            .iter()
            .find_map(|var| lookup(var).filter(|value| !value.trim().is_empty()))
            .unwrap_or_else(|| "vi".to_owned());
        Self { command }
    }

    /// Opens `place`, a path from `cwd`, and waits for the editor to end. The caller lends it the
    /// terminal first.
    ///
    /// # Errors
    /// The editor cannot be started.
    pub(crate) fn open(&self, place: &Place, cwd: &Path) -> io::Result<ExitStatus> {
        self.command(place, cwd).status()
    }

    /// The shell runs the editor as the user wrote it, words included, with the file and its line
    /// in the form the editor reads.
    fn command(&self, place: &Place, cwd: &Path) -> Command {
        let path = place.path(cwd);
        let path = path.to_string_lossy();
        let mut command = Command::new("/bin/sh");
        command
            .current_dir(cwd)
            .arg("-c")
            .arg(format!("{} \"$@\"", self.command))
            .arg("editor");
        match place.line(cwd) {
            None => command.arg(path.as_ref()),
            Some(line) => match self.family() {
                Family::Goto => command.arg("--goto").arg(format!("{path}:{line}")),
                Family::Suffix => command.arg(format!("{path}:{line}")),
                Family::Plus => command.arg(format!("+{line}")).arg(path.as_ref()),
            },
        };
        command
    }

    /// How the editor takes a line, from the name of its program.
    fn family(&self) -> Family {
        let program = self.command.split_whitespace().next().unwrap_or_default();
        match program.rsplit('/').next().unwrap_or(program) {
            "code" | "codium" | "code-insiders" | "cursor" | "windsurf" => Family::Goto,
            "hx" | "helix" | "zed" | "subl" => Family::Suffix,
            _ => Family::Plus,
        }
    }
}

enum Family {
    /// `--goto file:line`, as VS Code and its forks read it.
    Goto,
    /// `file:line`.
    Suffix,
    /// `+line file`, as vi, Vim, Neovim, Emacs, nano and most others read it.
    Plus,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(editor: &str, place: &Place, cwd: &Path) -> Vec<String> {
        let editor = Editor::from_env(|var| (var == "EDITOR").then(|| editor.to_owned()));
        editor
            .command(place, cwd)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn visual_comes_before_editor_and_vi_is_the_last_resort() {
        let both = |var: &str| match var {
            "VISUAL" => Some("nvim".to_owned()),
            "EDITOR" => Some("nano".to_owned()),
            _ => None,
        };
        assert_eq!(Editor::from_env(both).command, "nvim");
        let blank = |var: &str| (var == "VISUAL").then(|| " ".to_owned());
        assert_eq!(Editor::from_env(blank).command, "vi");
    }

    #[test]
    fn a_location_reads_with_or_without_its_column() {
        assert_eq!(
            Place::located("src/date.rs:141"),
            Some(Place {
                path: "src/date.rs".into(),
                line: Line::At(141)
            })
        );
        assert_eq!(
            Place::located("src/date.rs:141:9").map(|place| place.line),
            Some(Line::At(141))
        );
        assert_eq!(Place::located("src/date.rs"), None);
        assert_eq!(Place::located(":3"), None);
    }

    #[test]
    fn each_editor_gets_the_line_in_its_own_form() {
        let cwd = Path::new("/work");
        let place = Place::located("src/a.rs:12").unwrap();
        assert_eq!(
            args("vim", &place, cwd),
            ["-c", "vim \"$@\"", "editor", "+12", "/work/src/a.rs"]
        );
        assert_eq!(
            args("/usr/bin/code --wait", &place, cwd)[3..],
            ["--goto", "/work/src/a.rs:12"]
        );
        assert_eq!(args("hx", &place, cwd)[3..], ["/work/src/a.rs:12"]);
        assert_eq!(
            args("vim", &Place::file("/abs/b.rs"), cwd)[3..],
            ["/abs/b.rs"]
        );
    }

    #[test]
    fn an_edit_opens_at_the_line_that_holds_its_text() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "fn a() {}\n  let x = 1;\n").unwrap();

        let found = Place::holding("a.rs", "let x = 1;");
        let missing = Place::holding("a.rs", "nowhere");

        assert_eq!(found.line(dir.path()), Some(2));
        assert_eq!(missing.line(dir.path()), None);
        assert_eq!(Place::holding("a.rs", "  ").line, Line::Top);
    }
}
