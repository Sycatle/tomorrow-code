//! The `AGENTS.md` and `CLAUDE.md` hierarchy, read once at the start of a session and rendered the
//! way Claude Code frames it for the model (ADR 0019).
//!
//! Order, from the least to the most specific, so that the last file wins on a conflict:
//! 1. the user's `AGENTS.md` then `CLAUDE.md`, in each user directory (`~/.claude`, `~/.agents`,
//!    the config directory of tmrw);
//! 2. for each directory from the git root down to the working directory, `AGENTS.md`, `CLAUDE.md`
//!    then `.claude/CLAUDE.md`. Outside a git repository, the working directory only.
//!
//! A file is delivered once: one that `@AGENTS.md` imports (or that is a symbolic link to it) is
//! not repeated, and a `CLAUDE.md` that holds nothing else than that import is left out.
//!
//! A line of a file may import another with `@path` (relative to the importing file, `~/` for the
//! home directory, or absolute). An imported file follows the file that imports it, with its own
//! heading, up to [`MAX_IMPORT_DEPTH`] levels deep. `@path` inside a code span or a fenced block is
//! text, not an import. HTML block comments are dropped, as Claude Code does. The imports of a
//! project file stay within the project (the git root, else the working directory) and the user
//! directories, after symbolic links are resolved; any other is ignored with a warning.
//!
//! Not read yet: the managed policy file, `CLAUDE.local.md` and `.claude/rules`.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// How many levels of `@imports` are followed, as Claude Code.
pub const MAX_IMPORT_DEPTH: usize = 5;

/// How much of an instruction file is read: about 64 000 tokens, far beyond the 40 000 characters
/// Claude Code recommends keeping `CLAUDE.md` under.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;

/// The frame of the rendering, as Claude Code writes it in the first user message (written from
/// its output; the repository holds no reference copy). Its `# currentDate` part is not here: the
/// date belongs to the environment message, which differs from one worktree to the next.
const OPENING: &str = "<system-reminder>\nAs you answer the user's questions, you can use the \
following context:\n# claudeMd\n";
const CLOSING: &str = "\n\n      IMPORTANT: this context may or may not be relevant to your tasks. \
You should not respond to this context unless it is highly relevant to your task.\n\
</system-reminder>\n";

/// Opens the files: the sentence Claude Code puts before them.
const PREAMBLE: &str = "Codebase and user instructions are shown below. Be sure to adhere to \
these instructions. IMPORTANT: These instructions OVERRIDE any default behavior and you MUST \
follow them exactly as written.";

/// Whose instructions a file holds: it decides the description Claude Code gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    User,
    Project,
}

impl Scope {
    fn description(self) -> &'static str {
        match self {
            Self::User => "user's private global instructions for all projects",
            Self::Project => "project instructions, checked into the codebase",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InstructionFile {
    path: PathBuf,
    scope: Scope,
    content: String,
}

/// The instruction files of a session, in the order the model reads them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Instructions {
    files: Vec<InstructionFile>,
    warnings: Vec<String>,
}

impl Instructions {
    /// Reads the hierarchy. `user_dirs` are the directories that hold the user's files, the least
    /// specific first (the Claude config directory, `~/.claude` or `$CLAUDE_CONFIG_DIR`, then
    /// `~/.agents` and the config directory of tmrw), `home` the home directory that `@~/…` imports start from.
    ///
    /// An import of a project file stays within the project and the user directories, symbolic
    /// links resolved: any other is left out, with a warning.
    pub fn load(user_dirs: &[&Path], home: Option<&Path>, cwd: &Path) -> Self {
        let project_dirs = project_dirs(cwd);
        let bounds = project_dirs
            .first()
            .into_iter()
            .copied()
            .chain(user_dirs.iter().copied())
            .filter_map(|dir| dir.canonicalize().ok())
            .collect();
        let mut reader = Reader::new(home, bounds);
        for dir in user_dirs {
            reader.read(&dir.join("AGENTS.md"), Scope::User, 0);
            reader.read(&dir.join("CLAUDE.md"), Scope::User, 0);
        }
        for dir in project_dirs {
            reader.read(&dir.join("AGENTS.md"), Scope::Project, 0);
            reader.read(&dir.join("CLAUDE.md"), Scope::Project, 0);
            reader.read(&dir.join(".claude").join("CLAUDE.md"), Scope::Project, 0);
        }
        Self {
            files: reader.files.into_iter().flatten().collect(),
            warnings: reader.warnings,
        }
    }

    /// What the person should know about the files read: the imports that were left out.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The files read, in order, imports included.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|file| file.path.as_path())
    }

    /// The context message of the session (ADR 0015): the files in a `<system-reminder>` block, the
    /// frame of the first user message of Claude Code, or `None` when no file holds anything.
    /// The session writes it once, at its start, and the journal keeps its bytes.
    pub fn render(&self) -> Option<String> {
        if self.files.is_empty() {
            return None;
        }
        let mut text = format!("{OPENING}{PREAMBLE}");
        for file in &self.files {
            let _ = write!(
                text,
                "\n\nContents of {} ({}):\n\n{}",
                file.path.display(),
                file.scope.description(),
                file.content
            );
        }
        text.push_str(CLOSING);
        Some(text)
    }

    /// Whether `text` is a context message rendered by [`Instructions::render`], as the journal
    /// holds it.
    pub fn is_context(text: &str) -> bool {
        text.starts_with(OPENING)
    }
}

/// The text of `path`, its first `MAX_FILE_BYTES` bytes at most: a file that is not a note
/// (a log named `CLAUDE.md`, an import of a huge file) must not fill the context message nor
/// hold the start of the session. `None` when it cannot be read.
fn read_bounded(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let cut = bytes.len() as u64 > MAX_FILE_BYTES;
    bytes.truncate(MAX_FILE_BYTES as usize);
    let text = String::from_utf8_lossy(&bytes);
    // The cut may fall inside a character.
    Some(if cut {
        text.trim_end_matches('\u{FFFD}').to_owned()
    } else {
        text.into_owned()
    })
}

/// From the git root down to `cwd`; `cwd` alone outside a repository.
fn project_dirs(cwd: &Path) -> Vec<&Path> {
    let mut dirs = Vec::new();
    for dir in cwd.ancestors() {
        dirs.push(dir);
        if dir.join(".git").exists() {
            dirs.reverse();
            return dirs;
        }
    }
    vec![cwd]
}

/// Reads files and the imports they name. The slots keep an importing file ahead of its imports
/// while the recursion fills them in.
struct Reader {
    home: Option<PathBuf>,
    /// Where the imports of a project file may lead, symbolic links resolved.
    bounds: Vec<PathBuf>,
    seen: HashSet<PathBuf>,
    files: Vec<Option<InstructionFile>>,
    warnings: Vec<String>,
}

impl Reader {
    fn new(home: Option<&Path>, bounds: Vec<PathBuf>) -> Self {
        Self {
            home: home.map(Path::to_path_buf),
            bounds,
            seen: HashSet::new(),
            files: Vec::new(),
            warnings: Vec::new(),
        }
    }

    fn read(&mut self, path: &Path, scope: Scope, depth: usize) {
        if !path.is_file() {
            return;
        }
        // A file reached twice (an import cycle, `~/.claude/CLAUDE.md` read as a project file when
        // the working directory is the home) is read once.
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if !self.seen.insert(key) {
            return;
        }
        let Some(raw) = read_bounded(path) else {
            return;
        };
        let content = without_comments(&raw);
        let content = content.trim();
        let base = path.parent().unwrap_or(Path::new(""));
        // `CLAUDE.md` that holds only `@AGENTS.md` says nothing the model has not read yet.
        if content.is_empty() || self.only_repeats(content, base) {
            return;
        }
        self.files.push(Some(InstructionFile {
            path: path.to_path_buf(),
            scope,
            content: content.to_owned(),
        }));
        if depth >= MAX_IMPORT_DEPTH {
            return;
        }
        for import in imports(content) {
            let target = self.resolve(&import, base);
            if scope == Scope::Project && !self.within_bounds(&target, &import, path) {
                continue;
            }
            self.read(&target, scope, depth + 1);
        }
    }

    /// Whether a project file may import `target`. A target that does not exist is not read, so
    /// it passes; one that leads outside the bounds is left out with a warning.
    fn within_bounds(&mut self, target: &Path, import: &str, importer: &Path) -> bool {
        let Ok(real) = target.canonicalize() else {
            return true;
        };
        if self.bounds.iter().any(|bound| real.starts_with(bound)) {
            return true;
        }
        self.warnings.push(format!(
            "{}: the import @{import} is ignored, since {} is outside the project and the user \
             instruction directories",
            importer.display(),
            real.display()
        ));
        false
    }

    /// Whether `content` is nothing but imports of files that were read already.
    fn only_repeats(&self, content: &str, base: &Path) -> bool {
        let found = imports(content);
        if found.is_empty() {
            return false;
        }
        let mut rest = content.to_owned();
        for import in &found {
            let target = self.resolve(import, base);
            let key = target.canonicalize().unwrap_or(target);
            if !self.seen.contains(&key) {
                return false;
            }
            rest = rest.replace(&format!("@{import}"), "");
        }
        rest.trim().is_empty()
    }

    fn resolve(&self, import: &str, base: &Path) -> PathBuf {
        match (import.strip_prefix("~/"), &self.home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => base.join(import),
        }
    }
}

/// Drops the HTML comments that start a block (a line beginning with `<!--`), through their
/// `-->`, keeping what follows it on that line. Fenced code is left alone.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fenced = false;
    let mut in_comment = false;
    for line in text.lines() {
        let mut rest = line;
        if in_comment {
            match rest.find("-->") {
                Some(end) => {
                    in_comment = false;
                    rest = &rest[end + 3..];
                    if rest.trim().is_empty() {
                        continue;
                    }
                }
                None => continue,
            }
        } else if is_fence(line) {
            fenced = !fenced;
        } else if !fenced && line.trim_start().starts_with("<!--") {
            let start = line.find("<!--").unwrap_or(0) + 4;
            match line[start..].find("-->") {
                Some(end) => rest = &line[start + end + 3..],
                None => {
                    in_comment = true;
                    continue;
                }
            }
            if rest.trim().is_empty() {
                continue;
            }
        }
        out.push_str(rest);
        out.push('\n');
    }
    out
}

fn is_fence(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("```") || line.starts_with("~~~")
}

/// The `@path` imports of a file, in order of appearance.
fn imports(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if is_fence(line) {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let line = without_code_spans(line);
        let mut previous_is_space = true;
        for (at, ch) in line.char_indices() {
            if ch == '@' && previous_is_space {
                let path = import_path(&line[at + 1..]);
                if !path.is_empty() {
                    found.push(path);
                }
            }
            previous_is_space = ch.is_whitespace();
        }
    }
    found
}

fn without_code_spans(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_span = false;
    for ch in line.chars() {
        if ch == '`' {
            in_span = !in_span;
        } else if !in_span {
            out.push(ch);
        }
    }
    out
}

/// The path that starts `text`: up to the first space, where `\ ` stands for a space of the name.
/// A fragment (`#section`) and the punctuation that ends a sentence are not part of it.
fn import_path(text: &str) -> String {
    let mut path = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&' ') => {
                path.push(' ');
                chars.next();
            }
            ch if ch.is_whitespace() || ch == '#' => break,
            ch => path.push(ch),
        }
    }
    path.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']'])
        .to_owned()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    struct Tree {
        dir: tempfile::TempDir,
    }

    impl Tree {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn path(&self, relative: &str) -> PathBuf {
            self.dir.path().join(relative)
        }

        fn file(&self, relative: &str, content: &str) -> PathBuf {
            let path = self.path(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }

        fn repo(&self, relative: &str) {
            fs::create_dir_all(self.path(relative).join(".git")).unwrap();
        }

        fn load(&self, cwd: &str) -> Instructions {
            Instructions::load(
                &[&self.path("home/.claude"), &self.path("home/.config/tmrw")],
                Some(&self.path("home")),
                &self.path(cwd),
            )
        }
    }

    fn contents(instructions: &Instructions) -> Vec<&str> {
        instructions
            .files
            .iter()
            .map(|file| file.content.as_str())
            .collect()
    }

    #[test]
    fn the_hierarchy_runs_from_the_user_to_the_working_directory() {
        let tree = Tree::new();
        tree.repo("repo");
        tree.file("home/.claude/CLAUDE.md", "user");
        tree.file("above/CLAUDE.md", "above the repo");
        tree.file("repo/CLAUDE.md", "root");
        tree.file("repo/.claude/CLAUDE.md", "root dot-claude");
        tree.file("repo/app/CLAUDE.md", "app");
        tree.file("repo/app/web/.claude/CLAUDE.md", "web dot-claude");
        tree.file("repo/app/web/CLAUDE.md", "web");
        tree.file("repo/other/CLAUDE.md", "a sibling");

        let loaded = tree.load("repo/app/web");

        assert_eq!(
            contents(&loaded),
            [
                "user",
                "root",
                "root dot-claude",
                "app",
                "web",
                "web dot-claude"
            ]
        );
    }

    #[test]
    fn agents_md_comes_before_claude_md_at_each_level() {
        let tree = Tree::new();
        tree.repo("repo");
        tree.file("home/.claude/CLAUDE.md", "user claude");
        tree.file("home/.config/tmrw/AGENTS.md", "user agents");
        tree.file("repo/CLAUDE.md", "root claude");
        tree.file("repo/AGENTS.md", "root agents");
        tree.file("repo/.claude/CLAUDE.md", "root dot-claude");
        tree.file("repo/app/CLAUDE.md", "app claude");
        tree.file("repo/app/AGENTS.md", "app agents");

        let loaded = tree.load("repo/app");

        assert_eq!(
            contents(&loaded),
            [
                "user claude",
                "user agents",
                "root agents",
                "root claude",
                "root dot-claude",
                "app agents",
                "app claude"
            ]
        );
    }

    #[test]
    fn a_claude_md_that_only_imports_agents_md_adds_nothing() {
        let tree = Tree::new();
        tree.file("p/AGENTS.md", "the rules");
        tree.file("p/CLAUDE.md", "@AGENTS.md\n");

        let loaded = tree.load("p");

        assert_eq!(contents(&loaded), ["the rules"]);
        assert_eq!(loaded.paths().count(), 1);
    }

    #[test]
    fn a_claude_md_that_says_more_than_its_import_keeps_its_own_text_once() {
        let tree = Tree::new();
        tree.file("p/AGENTS.md", "the rules");
        tree.file("p/CLAUDE.md", "@AGENTS.md\n\nClaude only: use plan mode.");

        let loaded = tree.load("p");

        assert_eq!(
            contents(&loaded),
            ["the rules", "@AGENTS.md\n\nClaude only: use plan mode."]
        );
    }

    #[test]
    fn a_claude_md_that_imports_a_missing_agents_md_is_read_as_before() {
        let tree = Tree::new();
        tree.file("p/CLAUDE.md", "@AGENTS.md\n");

        assert_eq!(contents(&tree.load("p")), ["@AGENTS.md"]);
    }

    #[test]
    fn a_symbolic_link_between_the_two_files_delivers_one() {
        let tree = Tree::new();
        let agents = tree.file("p/AGENTS.md", "the rules");
        std::os::unix::fs::symlink(&agents, tree.path("p/CLAUDE.md")).unwrap();
        tree.file("q/CLAUDE.md", "the other rules");
        std::os::unix::fs::symlink(tree.path("q/CLAUDE.md"), tree.path("q/AGENTS.md")).unwrap();

        assert_eq!(contents(&tree.load("p")), ["the rules"]);
        let linked = tree.load("q");
        assert_eq!(contents(&linked), ["the other rules"]);
        assert_eq!(
            linked.paths().next(),
            Some(tree.path("q/AGENTS.md").as_path())
        );
    }

    #[test]
    fn a_project_with_only_claude_md_renders_as_before() {
        let tree = Tree::new();
        let project = tree.file("p/CLAUDE.md", "use cargo\n");

        let text = tree.load("p").render().unwrap();

        assert_eq!(
            text,
            format!(
                "{OPENING}{PREAMBLE}\n\nContents of {} (project instructions, checked into the \
                 codebase):\n\nuse cargo{CLOSING}",
                project.display()
            )
        );
    }

    #[test]
    fn a_file_beyond_the_bound_is_cut_at_a_character() {
        let tree = Tree::new();
        // After one byte, two bytes a character: the cut falls inside the last character kept.
        let huge = format!("a{}", "é".repeat(MAX_FILE_BYTES as usize));
        tree.file("work/CLAUDE.md", &huge);

        let loaded = tree.load("work");

        let text = contents(&loaded)[0];
        assert_eq!(text.len(), MAX_FILE_BYTES as usize - 1);
        assert!(
            text[1..].chars().all(|ch| ch == 'é'),
            "no replacement character"
        );
    }

    #[test]
    fn outside_a_repository_only_the_working_directory_counts() {
        let tree = Tree::new();
        tree.file("a/CLAUDE.md", "parent");
        tree.file("a/b/CLAUDE.md", "here");

        assert_eq!(contents(&tree.load("a/b")), ["here"]);
    }

    #[test]
    fn a_git_file_marks_the_root_of_a_worktree() {
        let tree = Tree::new();
        tree.file("wt/.git", "gitdir: /elsewhere");
        tree.file("wt/CLAUDE.md", "root");
        tree.file("wt/src/CLAUDE.md", "src");
        tree.file("CLAUDE.md", "outside");

        assert_eq!(contents(&tree.load("wt/src")), ["root", "src"]);
    }

    #[test]
    fn imports_follow_their_file_with_their_own_heading() {
        let tree = Tree::new();
        let notes = tree.file("home/.claude/notes.md", "from home");
        tree.file(
            "proj/CLAUDE.md",
            "main @docs/style.md and @~/.claude/notes.md\nend",
        );
        let style = tree.file("proj/docs/style.md", "style, then @deep.md");
        tree.file("proj/docs/deep.md", "deep");
        tree.file("proj/.claude/CLAUDE.md", "second");

        let loaded = tree.load("proj");

        assert_eq!(
            contents(&loaded),
            [
                "main @docs/style.md and @~/.claude/notes.md\nend",
                "style, then @deep.md",
                "deep",
                "from home",
                "second"
            ]
        );
        let paths: Vec<_> = loaded.paths().collect();
        assert_eq!(paths[1], style);
        assert_eq!(paths[3], notes);
    }

    #[test]
    fn a_project_import_outside_the_project_and_the_user_directories_is_ignored_with_a_warning() {
        let tree = Tree::new();
        tree.repo("proj");
        tree.file("home/.ssh/id_rsa", "secret key");
        tree.file("home/notes.md", "home notes");
        tree.file("outside/other.md", "other");
        tree.file(
            "proj/CLAUDE.md",
            "see @../outside/other.md, @~/.ssh/id_rsa, @~/notes.md and @sub/ok.md",
        );
        tree.file("proj/sub/ok.md", "ok");

        let loaded = tree.load("proj/sub");

        assert_eq!(
            contents(&loaded),
            [
                "see @../outside/other.md, @~/.ssh/id_rsa, @~/notes.md and @sub/ok.md",
                "ok"
            ]
        );
        assert_eq!(loaded.warnings().len(), 3, "{:?}", loaded.warnings());
        assert!(loaded.warnings()[0].contains("@../outside/other.md"));
    }

    #[test]
    fn a_symbolic_link_inside_the_project_does_not_lead_out_of_it() {
        let tree = Tree::new();
        tree.repo("proj");
        let secret = tree.file("home/.ssh/id_rsa", "secret key");
        fs::create_dir_all(tree.path("proj")).unwrap();
        std::os::unix::fs::symlink(&secret, tree.path("proj/innocent.md")).unwrap();
        std::os::unix::fs::symlink(tree.path("home/.ssh"), tree.path("proj/dir")).unwrap();
        tree.file("proj/AGENTS.md", "@innocent.md and @dir/id_rsa");

        let loaded = tree.load("proj");

        assert_eq!(contents(&loaded), ["@innocent.md and @dir/id_rsa"]);
        assert_eq!(loaded.warnings().len(), 2, "{:?}", loaded.warnings());
    }

    #[test]
    fn a_user_file_may_import_anywhere() {
        let tree = Tree::new();
        tree.file("elsewhere/mine.md", "mine");
        tree.file("home/.claude/CLAUDE.md", "user @../../elsewhere/mine.md");

        let loaded = tree.load("proj");

        assert_eq!(contents(&loaded), ["user @../../elsewhere/mine.md", "mine"]);
        assert!(loaded.warnings().is_empty());
    }

    #[test]
    fn code_spans_and_fenced_blocks_do_not_import() {
        let tree = Tree::new();
        tree.file("p/a.md", "imported");
        tree.file("p/b.md", "never");
        tree.file("p/c.md", "never either");
        tree.file(
            "p/CLAUDE.md",
            "run `@b.md` or mail me@c.md\n```\n@b.md\n```\nsee @a.md.",
        );

        let loaded = tree.load("p");

        assert_eq!(loaded.files.len(), 2);
        assert_eq!(loaded.files[1].content, "imported");
    }

    #[test]
    fn a_cycle_and_a_missing_file_are_skipped_and_depth_is_bounded() {
        let tree = Tree::new();
        tree.file("p/CLAUDE.md", "root @a.md @missing.md @p");
        tree.file("p/a.md", "a @CLAUDE.md @b.md");
        for level in 0..8 {
            tree.file(
                &format!("p/chain{level}.md"),
                &format!("link {level} @chain{}.md", level + 1),
            );
        }
        tree.file("p/b.md", "b @chain0.md");

        let loaded = tree.load("p");

        // root (depth 0) → a (1) → b (2) → chain0 (3) → chain1 (4) → chain2 (5); chain3 is too deep.
        assert_eq!(loaded.files.len(), 6);
        assert!(loaded.paths().all(|path| !path.ends_with("chain3.md")));
    }

    #[test]
    fn comments_that_start_a_block_are_dropped() {
        let tree = Tree::new();
        tree.file(
            "p/CLAUDE.md",
            "<!-- one line -->\nkept <!-- inline stays -->\n<!--\nmany\nlines\n--> tail\n```\n<!-- code -->\n```\n",
        );

        let loaded = tree.load("p");

        assert_eq!(
            contents(&loaded),
            ["kept <!-- inline stays -->\n tail\n```\n<!-- code -->\n```"]
        );
    }

    #[test]
    fn a_file_reached_twice_is_read_once_and_empty_files_vanish() {
        let tree = Tree::new();
        tree.file("home/.claude/CLAUDE.md", "user");

        // The working directory is the home: `.claude/CLAUDE.md` is the user's file.
        let loaded = tree.load("home");
        assert_eq!(contents(&loaded), ["user"]);

        let blank = Tree::new();
        blank.file("p/CLAUDE.md", "  \n<!-- only a comment -->\n");
        assert!(blank.load("p").is_empty());
        assert_eq!(blank.load("p").render(), None);
    }

    #[test]
    fn the_rendering_frames_each_file_like_claude_code() {
        let tree = Tree::new();
        let user = tree.file("home/.claude/CLAUDE.md", "be brief\n");
        let project = tree.file("p/CLAUDE.md", "use cargo\n\n");

        let text = tree.load("p").render().unwrap();

        assert_eq!(
            text,
            format!(
                "{OPENING}{PREAMBLE}\n\nContents of {} (user's private global instructions for \
                 all projects):\n\nbe brief\n\nContents of {} (project instructions, checked \
                 into the codebase):\n\nuse cargo{CLOSING}",
                user.display(),
                project.display()
            )
        );
        assert!(text.starts_with("<system-reminder>\nAs you answer"));
        assert!(text.ends_with("</system-reminder>\n"));
        assert!(Instructions::is_context(&text));
        assert!(!Instructions::is_context("fix the bug"));
        assert_eq!(tree.load("p").render().unwrap(), text, "stable");
    }
}
