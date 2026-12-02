//! The instruction files Claude Code 2.1.330 reads as the session reads files, after the context
//! message: the `CLAUDE.md`, `.claude/CLAUDE.md`, `.claude/rules` and `CLAUDE.local.md` of the
//! directories between the project root and a file, when they are not above the working
//! directory, and the rules whose `paths:` match the file. Each is delivered once in a session.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::instructions::{ConditionalRule, Instructions, Reader, Sources, project_root};

/// What the model is told of the files under the working directory as the session reads them.
#[derive(Debug, Clone)]
pub struct Nested {
    reader: Reader,
    root: PathBuf,
    cwd: PathBuf,
    /// The rules with `paths:` not delivered yet.
    rules: Vec<Rule>,
    /// The directories whose files were read.
    scanned: HashSet<PathBuf>,
}

/// A rule with `paths:` and its globs, read with the syntax of `.gitignore`.
#[derive(Debug, Clone)]
struct Rule {
    file: ConditionalRule,
    globs: Gitignore,
}

impl Rule {
    fn new(file: ConditionalRule) -> Option<Self> {
        let mut builder = GitignoreBuilder::new(&file.base);
        for glob in &file.globs {
            builder.add_line(None, glob).ok()?;
        }
        let globs = builder.build().ok()?;
        Some(Self { file, globs })
    }

    fn matches(&self, path: &Path) -> bool {
        path.starts_with(&self.file.base)
            && self
                .globs
                .matched_path_or_any_parents(path, false)
                .is_ignore()
    }
}

impl Nested {
    /// What follows the context message `instructions` read from `sources`: none of its files
    /// is delivered again.
    pub fn new(sources: &Sources<'_>, instructions: &Instructions) -> Self {
        let mut reader = Reader::new(sources);
        for file in instructions.files() {
            reader.mark(&file.path);
        }
        Self {
            reader,
            root: project_root(sources.cwd).to_path_buf(),
            cwd: sources.cwd.to_path_buf(),
            rules: instructions
                .conditional()
                .iter()
                .cloned()
                .filter_map(Rule::new)
                .collect(),
            scanned: HashSet::new(),
        }
    }

    /// Counts the files a notice of the past delivered (`--continue`, `--resume`).
    pub fn recall(&mut self, notice: &str) {
        for line in notice.lines() {
            if let Some(path) = line
                .strip_prefix(OPENING)
                .and_then(|rest| rest.strip_suffix(':'))
            {
                self.reader.mark(Path::new(path));
            }
        }
    }

    /// The instruction files the session has to read with `file`, which it has just read or
    /// written; `None` when there is none it has not delivered yet.
    pub fn read(&mut self, file: &Path) -> Option<String> {
        let file = normalized(&self.cwd.join(file));
        if !file.starts_with(&self.root) {
            return None;
        }
        let mut dirs = file
            .parent()?
            .ancestors()
            .take_while(|dir| dir.starts_with(&self.root))
            .filter(|dir| !self.cwd.starts_with(dir) && !self.scanned.contains(*dir))
            .map(Path::to_path_buf)
            .collect::<Vec<_>>();
        dirs.reverse();
        for dir in dirs {
            self.reader.project_level(&dir);
            self.scanned.insert(dir);
        }
        let found = self.reader.take_conditional();
        self.rules.extend(found.into_iter().filter_map(Rule::new));
        let (matched, rest) = std::mem::take(&mut self.rules)
            .into_iter()
            .partition::<Vec<_>, _>(|rule| rule.matches(&file));
        self.rules = rest;
        for rule in matched {
            self.reader.read(&rule.file.path, rule.file.scope, 0);
        }
        let files = self.reader.take_files();
        if files.is_empty() {
            return None;
        }
        let mut text = String::new();
        for file in files {
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(OPENING);
            text.push_str(&file.path.display().to_string());
            text.push_str(":\n");
            text.push_str(&file.content);
        }
        Some(text)
    }
}

/// `path` without its `.` and `..`, as the model means it: `..` must not lead out of the project
/// unseen.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// How Claude Code opens a file it reads with another.
const OPENING: &str = "Contents of ";

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn open(root: &Path) -> Nested {
        let sources = Sources {
            managed: None,
            user_dirs: &[],
            home: None,
            cwd: root,
            additional: &[],
            excludes: &[],
            memory: None,
        };
        Nested::new(&sources, &Instructions::load(&sources))
    }

    #[test]
    fn a_subdirectory_gives_its_files_once_with_the_first_file_read_under_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("p");
        fs::create_dir_all(root.join(".git")).unwrap();
        write(&root.join("CLAUDE.md"), "root");
        write(&root.join("a/CLAUDE.md"), "in a");
        write(&root.join("a/b/CLAUDE.local.md"), "local b");
        write(&root.join("a/b/main.rs"), "");
        let mut nested = open(&root);
        let text = nested.read(&root.join("a/b/main.rs")).unwrap();
        assert_eq!(
            text,
            format!(
                "Contents of {}:\nin a\n\nContents of {}:\nlocal b",
                root.join("a/CLAUDE.md").display(),
                root.join("a/b/CLAUDE.local.md").display()
            )
        );
        assert_eq!(nested.read(Path::new("a/b/main.rs")), None);
        assert_eq!(nested.read(&root.join("main.rs")), None);
        // Out of the project, whatever the path says.
        write(&root.join("../out/CLAUDE.md"), "out");
        assert_eq!(nested.read(&root.join("a/../../out/x.rs")), None);
    }

    #[test]
    fn a_rule_with_paths_loads_with_a_file_it_matches() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        write(
            &root.join(".claude/rules/rust.md"),
            "---\npaths: \"src/**/*.rs\"\n---\nUse anyhow.",
        );
        let mut nested = open(&root);
        assert_eq!(nested.read(&root.join("README.md")), None);
        let rule = root.join(".claude/rules/rust.md");
        assert_eq!(
            nested.read(&root.join("src/x/lib.rs")).unwrap(),
            format!("Contents of {}:\nUse anyhow.", rule.display())
        );
        assert_eq!(nested.read(&root.join("src/main.rs")), None);
    }

    #[test]
    fn a_resumed_session_does_not_deliver_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        write(&root.join("a/CLAUDE.md"), "in a");
        let mut nested = open(&root);
        nested.recall(&format!(
            "Contents of {}:\nin a",
            root.join("a/CLAUDE.md").display()
        ));
        assert_eq!(nested.read(&root.join("a/x.rs")), None);
    }
}
