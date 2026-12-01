//! The environment of a session (ADR 0015): what differs from one worktree to the next. It opens
//! the conversation after the project context, in a block of its own, out of the system prompt
//! and of the frozen context, which sessions in other worktrees and folders share in the cache.

use std::path::Path;

const OPENING: &str = "<system-reminder>\n# environment\n";
const CLOSING: &str = "\n</system-reminder>\n";

/// The environment block of a session in a working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    text: String,
}

impl Environment {
    pub fn new(cwd: &Path) -> Self {
        Self {
            text: format!("{OPENING}Working directory: {}{CLOSING}", cwd.display()),
        }
    }

    /// The text of the block, which the session writes once, at its start.
    pub fn render(&self) -> &str {
        &self.text
    }

    /// Whether `text` is an environment block rendered by [`Environment::render`], as the
    /// journal holds it.
    pub fn is_environment(text: &str) -> bool {
        text.starts_with(OPENING)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_block_names_the_working_directory_and_is_recognized() {
        let environment = Environment::new(Path::new("/work/project"));

        assert_eq!(
            environment.render(),
            "<system-reminder>\n# environment\nWorking directory: /work/project\n</system-reminder>\n"
        );
        assert!(Environment::is_environment(environment.render()));
        assert!(!Environment::is_environment("fix the bug"));
        assert!(!crate::Instructions::is_context(environment.render()));
    }
}
