//! The instruction files Claude Code 2.1.330 reads as the session reads files, after the context
//! message: the `CLAUDE.md`, `.claude/CLAUDE.md`, `.claude/rules` and `CLAUDE.local.md` of the
//! directories between the project root and a file, when they are not above the working
//! directory, and the rules whose `paths:` match the file. Each is delivered once in a session; a
//! resumed session delivers again, as Claude Code does, only those that changed since.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use crate::instructions::{ConditionalRule, Instructions, Reader, Sources, heading, project_root};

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
    /// The files a resumed conversation delivered, as it delivered them, not met again yet.
    recalled: HashMap<PathBuf, String>,
    /// The files delivered since [`Self::take_loads`], for `InstructionsLoaded` hooks.
    loads: Vec<LazyLoad>,
    /// The rules with `paths:` of the directories `/add-dir` adds, and how many were taken.
    added: AddedRules,
    added_taken: usize,
    /// The rules and the files delivered so far, to deliver again after a compaction.
    given_rules: Vec<Rule>,
    given_files: Vec<PathBuf>,
}

/// The rules with `paths:` of the directories `/add-dir` adds while the session runs, as
/// `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD` loads them: each conversation of the session
/// takes them into its loading on demand.
#[derive(Debug, Clone, Default)]
pub struct AddedRules(Arc<Mutex<Vec<ConditionalRule>>>);

impl AddedRules {
    /// Adds the rules with `paths:` that `instructions`, those of an added directory, found.
    pub fn add(&self, instructions: &Instructions) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(instructions.conditional().iter().cloned());
    }

    /// The rules added after the first `taken`.
    fn since(&self, taken: usize) -> Vec<ConditionalRule> {
        let rules = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        rules.get(taken..).unwrap_or_default().to_vec()
    }
}

/// An instruction file delivered as the session read another, as `InstructionsLoaded` hooks hear
/// of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LazyLoad {
    pub path: PathBuf,
    /// `Managed`, `User`, `Project` or `Local`.
    pub memory_type: &'static str,
    /// `nested_traversal`, `path_glob_match` or `include`.
    pub reason: &'static str,
    /// The `paths:` of a rule that matched.
    pub globs: Vec<String>,
    /// The file the session read or wrote.
    pub trigger: PathBuf,
    /// The file that imports it, for an import.
    pub parent: Option<PathBuf>,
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
            recalled: HashMap::new(),
            loads: Vec::new(),
            added: AddedRules::default(),
            added_taken: 0,
            given_rules: Vec::new(),
            given_files: Vec::new(),
        }
    }

    /// Forgets what was delivered: a compaction drops the reminders that carried it, so the files
    /// follow their file again, and are delivered with the next one the session reads under them.
    pub fn forget(&mut self) {
        for path in std::mem::take(&mut self.given_files) {
            self.reader.unmark(&path);
        }
        self.scanned.clear();
        self.recalled.clear();
        for rule in std::mem::take(&mut self.given_rules) {
            if !self
                .rules
                .iter()
                .any(|known| known.file.path == rule.file.path)
            {
                self.rules.push(rule);
            }
        }
    }

    /// Where `/add-dir` puts the rules with `paths:` of the directories it adds.
    pub fn added_rules(&self) -> AddedRules {
        self.added.clone()
    }

    /// Counts `path` as delivered: what changes in it is told as a change of the session, not
    /// delivered again.
    pub fn delivered(&mut self, path: &Path) {
        self.reader.mark(path);
        self.recalled.remove(path);
    }

    /// The files delivered since the last call, taken.
    pub fn take_loads(&mut self) -> Vec<LazyLoad> {
        std::mem::take(&mut self.loads)
    }

    /// Takes up the files a notice of the past delivered (`--continue`, `--resume`): when the
    /// session meets one again, it is delivered again only if its content changed since, as
    /// Claude Code compares it with the copy its transcript holds. A copy that runs into what
    /// another reminder of the same notice says never equals the file: it is delivered again
    /// rather than missed.
    pub fn recall(&mut self, notice: &str) {
        if let Some((_, copies)) = deliveries(notice) {
            self.recalled.extend(copies);
        }
    }

    /// The instruction files the session has to read with `file`, which it has just read or
    /// written; `None` when there is none it has not delivered yet.
    pub fn read(&mut self, file: &Path) -> Option<String> {
        let file = normalized(&self.cwd.join(file));
        let added = self.added.since(self.added_taken);
        self.added_taken += added.len();
        self.rules.extend(added.into_iter().filter_map(Rule::new));
        // Out of the project, only the rules of the added directories apply.
        if file.starts_with(&self.root) {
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
            for rule in found.into_iter().filter_map(Rule::new) {
                if !self
                    .rules
                    .iter()
                    .any(|known| known.file.path == rule.file.path)
                {
                    self.rules.push(rule);
                }
            }
        }
        let (matched, rest) = std::mem::take(&mut self.rules)
            .into_iter()
            .partition::<Vec<_>, _>(|rule| rule.matches(&file));
        self.rules = rest;
        self.given_rules.extend(matched.iter().cloned());
        for rule in &matched {
            self.reader.read(&rule.file.path, rule.file.scope, 0);
        }
        let mut files = self.reader.take_files();
        // A recalled copy is compared once: met again, the file is followed as any other.
        files.retain(|file| self.recalled.remove(&file.path).as_ref() != Some(&file.content));
        if files.is_empty() {
            return None;
        }
        self.given_files
            .extend(files.iter().map(|file| file.path.clone()));
        for loaded in &files {
            let Some(memory_type) = loaded.scope.memory_type() else {
                continue;
            };
            let rule = matched.iter().find(|rule| rule.file.path == loaded.path);
            let reason = match (rule, &loaded.parent) {
                (_, Some(_)) => "include",
                (Some(_), None) => "path_glob_match",
                (None, None) => "nested_traversal",
            };
            self.loads.push(LazyLoad {
                path: loaded.path.clone(),
                memory_type,
                reason,
                globs: rule.map(|rule| rule.file.globs.clone()).unwrap_or_default(),
                trigger: file.clone(),
                parent: loaded.parent.clone(),
            });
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

/// The files `notice` delivered as the session read others, each with its copy, and where the
/// first of them opens; `None` when it delivered none. A copy that runs into what another
/// reminder of the same notice says keeps it.
pub(crate) fn deliveries(notice: &str) -> Option<(usize, Vec<(PathBuf, String)>)> {
    let lines = notice.lines().collect::<Vec<_>>();
    let heading_at = |at: usize| {
        let line = lines[at];
        // The files of the context message and of a change name their scope.
        if heading(line, OPENING).is_some() {
            return None;
        }
        let path = line.strip_prefix(OPENING)?.strip_suffix(':')?;
        // The copy follows on the next line; a notice of a change leaves a blank one.
        let opens = (at == 0 || lines[at - 1].is_empty())
            && lines.get(at + 1).is_some_and(|line| !line.is_empty());
        opens.then_some(path)
    };
    let starts = (0..lines.len())
        .filter_map(|at| heading_at(at).map(|path| (at, path)))
        .collect::<Vec<_>>();
    let (first, _) = starts.first()?;
    let offset = lines[..*first].iter().map(|line| line.len() + 1).sum();
    let copies = starts
        .iter()
        .enumerate()
        .map(|(n, (at, path))| {
            let end = starts.get(n + 1).map_or(lines.len(), |(next, _)| next - 1);
            (PathBuf::from(path), lines[at + 1..end].join("\n"))
        })
        .collect();
    Some((offset, copies))
}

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
            group: None,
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
    fn a_resumed_session_delivers_again_only_what_changed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        let (a, b, rule) = (
            root.join("a/CLAUDE.md"),
            root.join("b/CLAUDE.md"),
            root.join(".claude/rules/rust.md"),
        );
        write(&a, "in a\n\nsecond paragraph");
        write(&b, "in b");
        write(&rule, "---\npaths: \"**/*.rs\"\n---\nUse anyhow.");
        let told = format!(
            "These instruction files changed:\n\nContents of {} (project instructions, checked \
             into the codebase):\n\nroot\n\nContents of {}:\nin a\n\nsecond paragraph\n\n\
             Contents of {}:\nUse anyhow.\n\nContents of {}:\nin b\n\nOther reminder.",
            root.join("CLAUDE.md").display(),
            a.display(),
            rule.display(),
            b.display()
        );

        let mut nested = open(&root);
        nested.recall(&told);
        assert_eq!(nested.read(&root.join("a/x.rs")), None);

        // Changed while no session ran: delivered again in full, once.
        write(&a, "in a");
        write(&rule, "---\npaths: \"**/*.rs\"\n---\nUse thiserror.");
        let mut nested = open(&root);
        nested.recall(&told);
        assert_eq!(
            nested.read(&root.join("a/x.rs")).unwrap(),
            format!(
                "Contents of {}:\nin a\n\nContents of {}:\nUse thiserror.",
                a.display(),
                rule.display()
            )
        );
        assert_eq!(nested.read(&root.join("a/y.rs")), None);
        // A copy that runs into another reminder is delivered again rather than missed.
        assert_eq!(
            nested.read(&root.join("b/x.txt")).unwrap(),
            format!("Contents of {}:\nin b", b.display())
        );
    }
}
