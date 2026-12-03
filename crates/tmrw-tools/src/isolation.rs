//! `isolation` of an agent: where a subagent works, and what its report says of it.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Where a subagent works apart from the checkout of its session. A closed family: tmrw has no
/// `remote` agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    /// A git worktree of its own, made for its run (Claude Code's `isolation: "worktree"`).
    Worktree,
}

impl Isolation {
    /// The isolation `value` of the definition of `agent` names. Any other value is ignored, with
    /// Claude Code's warning in the log, `remote` too.
    pub(crate) fn of(value: &str, agent: &str) -> Option<Self> {
        match value.trim() {
            "worktree" => Some(Self::Worktree),
            other => {
                tracing::warn!(
                    "Agent file {agent} has invalid isolation value '{other}'. Valid options: \
                     worktree"
                );
                None
            }
        }
    }
}

/// The worktree a subagent changed: kept on disk with its branch, which its report names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptWorktree {
    path: PathBuf,
    branch: String,
}

impl KeptWorktree {
    pub fn new(path: &Path, branch: &str) -> Self {
        Self {
            path: path.to_path_buf(),
            branch: branch.to_owned(),
        }
    }

    /// The lines Claude Code 2.1.330 ends the report with.
    fn lines(&self) -> String {
        format!(
            "\nworktreePath: {}\nworktreeBranch: {}",
            self.path.display(),
            self.branch
        )
    }
}

/// What a subagent that finished its task hands back: its final report, and the worktree it
/// changed, if it worked in one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub text: String,
    pub kept: Option<KeptWorktree>,
}

impl Report {
    /// A report with no worktree kept.
    pub fn text(text: String) -> Self {
        Self { text, kept: None }
    }

    /// The result `Task` gives: `text` made from the report as `shown` renders it, then the
    /// worktree, out of reach of the bound on the report.
    pub(crate) fn render(self, shown: impl FnOnce(String) -> String) -> String {
        let mut text = shown(self.text);
        if let Some(kept) = self.kept {
            text.push_str(&kept.lines());
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_worktree_is_an_isolation() {
        assert_eq!(Isolation::of(" worktree ", "a"), Some(Isolation::Worktree));
        assert_eq!(Isolation::of("remote", "a"), None);
        assert_eq!(Isolation::of("container", "a"), None);
    }

    #[test]
    fn a_kept_worktree_ends_the_report_after_what_shows_it() {
        let report = Report {
            text: "done".into(),
            kept: Some(KeptWorktree::new(
                Path::new("/r/.claude/worktrees/agent-a1"),
                "worktree-agent-a1",
            )),
        };
        assert_eq!(
            report.render(|text| text.to_uppercase()),
            "DONE\nworktreePath: /r/.claude/worktrees/agent-a1\nworktreeBranch: \
             worktree-agent-a1"
        );
        assert_eq!(Report::text("x".into()).render(|text| text), "x");
    }
}
