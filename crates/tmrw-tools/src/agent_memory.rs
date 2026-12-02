//! Where an agent keeps its memory from one run to the next (`memory:` of its definition), as
//! Claude Code 2.1.330 places it.

use std::path::{Path, PathBuf};

/// The scope of the memory of an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryScope {
    /// Under the user's configuration folder, for every project.
    User,
    /// In the project, shared through version control.
    Project,
    /// In the project, not checked in.
    Local,
}

impl MemoryScope {
    /// `user`, `project` or `local`; anything else gives the agent no memory.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "user" => Some(Self::User),
            "project" => Some(Self::Project),
            "local" => Some(Self::Local),
            _ => None,
        }
    }

    /// The folder of the memory of `agent`: `agent-memory/<name>` of the user's configuration
    /// folder `config_dir`, `.claude/agent-memory/<name>` or `.claude/agent-memory-local/<name>`
    /// of the project `root`. Each character of the name other than a letter, a digit, `-` or
    /// `_` is turned to `-`. `None` for the user's scope without a configuration folder.
    pub fn dir(self, agent: &str, config_dir: Option<&Path>, root: &Path) -> Option<PathBuf> {
        let name = agent
            .chars()
            .map(|ch| match ch {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => ch,
                _ => '-',
            })
            .collect::<String>();
        let name = if name.is_empty() {
            "unknown".to_owned()
        } else {
            name
        };
        Some(match self {
            Self::User => config_dir?.join("agent-memory").join(name),
            Self::Project => root.join(".claude/agent-memory").join(name),
            Self::Local => root.join(".claude/agent-memory-local").join(name),
        })
    }

    /// How the memories of the scope are to be written, in Claude Code's words.
    pub fn guideline(self) -> &'static str {
        match self {
            Self::User => {
                "- Since this memory is user-scope, keep learnings general since they apply \
                 across all projects"
            }
            Self::Project => {
                "- Since this memory is project-scope and shared with your team via version \
                 control, tailor your memories to this project"
            }
            Self::Local => {
                "- Since this memory is local-scope (not checked into version control), tailor \
                 your memories to this project and machine"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_scope_has_its_folder_and_the_name_is_made_safe() {
        let (config, root) = (Some(Path::new("/home/u/.claude")), Path::new("/w"));
        let dir = |scope: MemoryScope, name: &str, config| scope.dir(name, config, root);
        assert_eq!(
            dir(MemoryScope::User, "plug:rev iew", config).unwrap(),
            Path::new("/home/u/.claude/agent-memory/plug-rev-iew")
        );
        assert_eq!(dir(MemoryScope::User, "reviewer", None), None);
        assert_eq!(
            dir(MemoryScope::Project, "reviewer", config).unwrap(),
            Path::new("/w/.claude/agent-memory/reviewer")
        );
        assert_eq!(
            dir(MemoryScope::Local, "reviewer", None).unwrap(),
            Path::new("/w/.claude/agent-memory-local/reviewer")
        );
        assert_eq!(MemoryScope::parse(" local "), Some(MemoryScope::Local));
        assert_eq!(MemoryScope::parse("team"), None);
    }
}
