//! The instruction files of Claude Code 2.1.330 and `AGENTS.md`, read once at the start of a session
//! and rendered the way Claude Code frames them for the model (ADR 0019).
//!
//! Order, from the least to the most specific, so that the last file wins on a conflict:
//! 1. the managed policy file (`/etc/claude-code/CLAUDE.md` on Linux) and its `.claude/rules`;
//! 2. the user's `AGENTS.md`, `CLAUDE.md` and `rules/*.md`, in each user directory (`~/.claude`,
//!    `~/.agents`, the config directory of tmrw);
//! 3. the folder of the group of the project, if it has one, as one level of the project;
//! 4. for each directory from the git root down to the working directory, `AGENTS.md`,
//!    `CLAUDE.md`, `.claude/CLAUDE.md`, `.claude/rules/*.md` then `CLAUDE.local.md`. Outside a git
//!    repository, the working directory only;
//! 5. with `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD`, for each directory of `--add-dir`,
//!    `CLAUDE.md`, `.claude/CLAUDE.md`, `.claude/rules/*.md` then `CLAUDE.local.md`;
//! 6. the index of the auto memory, `MEMORY.md` ([`AutoMemory`]).
//!
//! A rule whose frontmatter has `paths:` is left for when a matching file is read; the others
//! load with the files. A rules directory is read recursively, by name. `claudeMdExcludes`
//! leaves out the user, project and local files whose absolute path a pattern matches, and their
//! imports; the managed ones cannot be left out.
//!
//! A file is delivered once: one that `@AGENTS.md` imports (or that is a symbolic link to it) is
//! not repeated, and a `CLAUDE.md` that holds nothing else than that import is left out.
//!
//! A line of a file may import another with `@path` (relative to the importing file, `~/` for the
//! home directory, or absolute). An imported file follows the file that imports it, with its own
//! heading, up to [`MAX_IMPORT_DEPTH`] levels deep. `@path` inside a code span or a fenced block is
//! text, not an import. HTML block comments and a YAML frontmatter are dropped, as Claude Code
//! does. The imports of a project or local file stay within the project (the git root, else the
//! working directory) and the user directories, after symbolic links are resolved; any other is
//! ignored with a warning; those of a file of an added directory may also lead into the added
//! directories.
//!
//! The `CLAUDE.md` of the subdirectories and the rules with `paths:` come later, with the files
//! the session reads ([`crate::Nested`]); the files that change, after the next prompt
//! ([`crate::Changes`]).

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

use crate::memory::{AutoMemory, bounded_index};

/// How many levels of `@imports` are followed, as Claude Code.
pub const MAX_IMPORT_DEPTH: usize = 5;

/// How much of an instruction file is read: about 64 000 tokens, far beyond the 40 000 characters
/// Claude Code recommends keeping `CLAUDE.md` under.
pub const MAX_FILE_BYTES: u64 = 256 * 1024;

/// How deep a rules directory is read.
const MAX_RULES_DEPTH: usize = 8;

/// The frame of the rendering, as Claude Code 2.1.330 writes it in the first user message.
const OPENING: &str = "<system-reminder>\n";
const CLOSING: &str = "\n</system-reminder>";

/// The frame of the versions before, which the journals of older sessions hold.
const LEGACY_OPENING: &str = "<system-reminder>\nAs you answer the user's questions, you can use \
the following context:\n# claudeMd\n";

/// Opens the files: the sentence Claude Code puts before them.
const PREAMBLE: &str = "Codebase and user instructions are shown below. Be sure to adhere to \
these instructions. IMPORTANT: These instructions OVERRIDE any default behavior and you MUST \
follow them exactly as written.";

/// Renders one file as the context message and the reminders show it.
pub(crate) fn render_file(text: &mut String, file: &InstructionFile) {
    let _ = write!(
        text,
        "Contents of {} ({}):\n\n{}",
        file.path.display(),
        file.scope.description(),
        file.content
    );
}

/// The path and the scope a heading names, as [`render_file`] writes it after `lead`
/// (`Contents of `), or as the notice of a change does (`Changes to `).
pub(crate) fn heading<'a>(line: &'a str, lead: &str) -> Option<(&'a Path, Scope)> {
    let rest = line.strip_prefix(lead)?.strip_suffix("):")?;
    Scope::ALL.into_iter().find_map(|scope| {
        let path = rest.strip_suffix(scope.description())?.strip_suffix(" (")?;
        Some((Path::new(path), scope))
    })
}

/// The parts of a text that shows files one after the other, each opening a line after a blank
/// one with a heading; what the model is told of its memory folder ends the last.
pub(crate) fn sections(text: &str) -> Vec<&str> {
    let text = text.strip_prefix("\n\n").unwrap_or(text);
    let mut starts = vec![0];
    let mut end = text.len();
    for (at, _) in text.match_indices("\n\n") {
        let rest = &text[at + 2..];
        if AutoMemory::is_guidance(rest) {
            end = at;
            break;
        }
        let line = rest.lines().next().unwrap_or_default();
        if heading(line, "Contents of ").is_some()
            || heading(line, "Changes to ").is_some()
            || line.starts_with(NO_LONGER_PRESENT)
        {
            starts.push(at + 2);
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, start)| {
            let stop = starts.get(n + 1).map_or(end, |next| next - 2);
            &text[*start..stop]
        })
        .collect()
}

/// Opens the line that names a file gone since the model read it.
pub(crate) const NO_LONGER_PRESENT: &str = "Instructions no longer present: ";

/// Whose instructions a file holds: it decides the description Claude Code gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Managed,
    User,
    Project,
    Local,
    AutoMem,
}

impl Scope {
    /// `Managed`, `User`, `Project` or `Local`, as `InstructionsLoaded` hooks read it; none for
    /// the index of the auto memory.
    pub(crate) fn memory_type(self) -> Option<&'static str> {
        match self {
            Self::Managed => Some("Managed"),
            Self::User => Some("User"),
            Self::Project => Some("Project"),
            Self::Local => Some("Local"),
            Self::AutoMem => None,
        }
    }

    const ALL: [Self; 5] = [
        Self::Managed,
        Self::User,
        Self::Project,
        Self::Local,
        Self::AutoMem,
    ];

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Managed => "organization-managed policy instructions",
            Self::User => "user's private global instructions for all projects",
            Self::Project => "project instructions, checked into the codebase",
            Self::Local => "user's private project instructions, not checked in",
            Self::AutoMem => "user's auto-memory, persists across conversations",
        }
    }

    /// Whether `claudeMdExcludes` may leave a file of this scope out.
    fn excludable(self) -> bool {
        matches!(self, Self::User | Self::Project | Self::Local)
    }

    /// Whether the imports of a file of this scope must stay within the project and the user
    /// directories: a cloned repository must not make the session read the person's secrets.
    fn bounded(self) -> bool {
        matches!(self, Self::Project | Self::Local)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InstructionFile {
    pub(crate) path: PathBuf,
    pub(crate) scope: Scope,
    pub(crate) content: String,
    /// The file that imports it, for an import.
    pub(crate) parent: Option<PathBuf>,
}

/// An instruction file the session read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loaded<'a> {
    pub path: &'a Path,
    /// `Managed`, `User`, `Project` or `Local`, as Claude Code names the scopes.
    pub memory_type: &'static str,
    /// The file that imports it, for an import.
    pub parent: Option<&'a Path>,
}

/// Where the instruction files of a session are.
#[derive(Debug, Clone, Copy)]
pub struct Sources<'a> {
    /// The managed policy directory (`/etc/claude-code` on Linux), if the machine has one.
    pub managed: Option<&'a Path>,
    /// The directories that hold the user's files, the least specific first (the Claude config
    /// directory, `~/.claude` or `$CLAUDE_CONFIG_DIR`, then `~/.agents` and the config directory
    /// of tmrw).
    pub user_dirs: &'a [&'a Path],
    /// The home directory, that `@~/…` imports start from.
    pub home: Option<&'a Path>,
    pub cwd: &'a Path,
    /// The directories of `--add-dir` whose instruction files load, as Claude Code's do only with
    /// `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD`.
    pub additional: &'a [&'a Path],
    /// `claudeMdExcludes`: patterns of the absolute paths of the files to leave out.
    pub excludes: &'a [String],
    /// The auto memory of the project, unless it is turned off.
    pub memory: Option<&'a AutoMemory>,
    /// The folder of the group of the project: its files come between the user's and the
    /// project's, as those of a parent directory.
    pub group: Option<&'a Path>,
}

/// The managed policy directory of Claude Code on this platform.
pub fn managed_dir() -> &'static Path {
    Path::new(if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode"
    } else {
        "/etc/claude-code"
    })
}

/// The instruction files of a session, in the order the model reads them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Instructions {
    files: Vec<InstructionFile>,
    conditional: Vec<ConditionalRule>,
    /// What the model is told of the auto memory folder, after the files.
    memory: Option<String>,
    warnings: Vec<String>,
}

impl Instructions {
    /// Reads the files of `sources`, in the order of the module.
    ///
    /// An import of a project or local file stays within the project and the user directories,
    /// symbolic links resolved: any other is left out, with a warning.
    pub fn load(sources: &Sources<'_>) -> Self {
        let project_dirs = project_dirs(sources.cwd);
        let mut reader = Reader::new(sources);
        if let Some(managed) = sources.managed {
            reader.read(&managed.join("CLAUDE.md"), Scope::Managed, 0);
            reader.rules(&managed.join(".claude").join("rules"), Scope::Managed);
        }
        for dir in sources.user_dirs {
            reader.read(&dir.join("AGENTS.md"), Scope::User, 0);
            reader.read(&dir.join("CLAUDE.md"), Scope::User, 0);
            reader.rules(&dir.join("rules"), Scope::User);
        }
        if let Some(group) = sources.group.filter(|group| !project_dirs.contains(group)) {
            reader.project_level(group);
        }
        for dir in &project_dirs {
            reader.project_level(dir);
        }
        for dir in sources.additional {
            reader.additional_level(dir);
        }
        if let Some(memory) = sources.memory {
            reader.index(&memory.index());
        }
        Self {
            files: reader.take_files(),
            conditional: reader.take_conditional(),
            memory: sources.memory.map(AutoMemory::guidance),
            warnings: reader.warnings,
        }
    }

    /// The files of `dir`, a directory added while the session runs, as `--add-dir` reads them
    /// with `CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD`; `sources` gives the home and the
    /// excludes.
    pub fn of_added(sources: &Sources<'_>, dir: &Path) -> Self {
        let mut reader = Reader::new(sources);
        reader.additional_level(dir);
        Self {
            files: reader.take_files(),
            conditional: reader.take_conditional(),
            memory: None,
            warnings: reader.warnings,
        }
    }

    /// The files, each after its `Contents of` heading, as a reminder tells them mid-session;
    /// `None` without any.
    pub fn render_files(&self) -> Option<String> {
        if self.files.is_empty() {
            return None;
        }
        let mut text = String::from(PREAMBLE);
        for file in &self.files {
            text.push_str("\n\n");
            render_file(&mut text, file);
        }
        Some(text)
    }

    /// The files read, with their content.
    pub(crate) fn files(&self) -> &[InstructionFile] {
        &self.files
    }

    /// The files read, in order.
    pub(crate) fn into_files(self) -> Vec<InstructionFile> {
        self.files
    }

    /// The rules with `paths:` found, that no file of the context message holds.
    pub(crate) fn conditional(&self) -> &[ConditionalRule] {
        &self.conditional
    }

    /// What the person should know about the files read: the imports that were left out, the
    /// patterns that could not be read.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.memory.is_none()
    }

    /// The instruction files read, in order, as `InstructionsLoaded` hooks hear of them; the
    /// index of the auto memory is none.
    pub fn loaded(&self) -> impl Iterator<Item = Loaded<'_>> {
        self.files.iter().filter_map(|file| {
            let memory_type = file.scope.memory_type()?;
            Some(Loaded {
                path: &file.path,
                memory_type,
                parent: file.parent.as_deref(),
            })
        })
    }

    /// The files read, in order, imports included.
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|file| file.path.as_path())
    }

    /// The context message of the session (ADR 0015): the files in a `<system-reminder>` block,
    /// the frame of the first user message of Claude Code, followed in the same block by what the
    /// model is told of its memory folder; `None` when there is nothing to say. The session writes
    /// it once, at its start, and the journal keeps its bytes.
    pub fn render(&self) -> Option<String> {
        if self.files.is_empty() && self.memory.is_none() {
            return None;
        }
        let mut text = String::from(OPENING);
        if !self.files.is_empty() {
            text.push_str(PREAMBLE);
            for file in &self.files {
                text.push_str("\n\n");
                render_file(&mut text, file);
            }
        }
        if let Some(memory) = &self.memory {
            if !self.files.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(memory);
        }
        text.push_str(CLOSING);
        Some(text)
    }

    /// The files a context message rendered by [`Instructions::render`] shows, `text` without
    /// its `<system-reminder>` tags: what the model read of them, which a resumed session takes up
    /// again. `None` for another text.
    pub(crate) fn shown(text: &str) -> Option<Vec<InstructionFile>> {
        let rest = text.strip_prefix(PREAMBLE)?;
        Some(
            sections(rest)
                .into_iter()
                .filter_map(|section| {
                    let (line, content) = section.split_once("\n\n")?;
                    let (path, scope) = heading(line, "Contents of ")?;
                    Some(InstructionFile {
                        path: path.to_path_buf(),
                        scope,
                        content: content.to_owned(),
                        parent: None,
                    })
                })
                .collect(),
        )
    }

    /// Whether `text` is a context message rendered by [`Instructions::render`], as the journal
    /// holds it, by this version or an older one.
    pub fn is_context(text: &str) -> bool {
        text.strip_prefix(OPENING)
            .is_some_and(|rest| rest.starts_with(PREAMBLE) || AutoMemory::is_guidance(rest))
            || text.starts_with(LEGACY_OPENING)
    }
}

/// `claudeMdExcludes`: Claude Code matches each pattern against the absolute path of a file with
/// picomatch, where `*` stays within a directory and `**` crosses them.
#[derive(Debug, Clone, Default)]
struct Excludes(Option<GlobSet>);

impl Excludes {
    fn new(patterns: &[String], warnings: &mut Vec<String>) -> Self {
        let mut set = GlobSetBuilder::new();
        let mut any = false;
        for pattern in patterns.iter().filter(|pattern| !pattern.is_empty()) {
            match GlobBuilder::new(pattern).literal_separator(true).build() {
                Ok(glob) => {
                    set.add(glob);
                    any = true;
                }
                Err(error) => warnings.push(format!(
                    "claudeMdExcludes: the pattern {pattern} is ignored: {error}"
                )),
            }
        }
        Self(any.then(|| set.build().ok()).flatten())
    }

    fn excludes(&self, path: &Path) -> bool {
        self.0.as_ref().is_some_and(|set| set.is_match(path))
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

/// The git root of `cwd`, else `cwd`.
pub(crate) fn project_root(cwd: &Path) -> &Path {
    cwd.ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(cwd)
}

/// From the git root down to `cwd`; `cwd` alone outside a repository.
pub(crate) fn project_dirs(cwd: &Path) -> Vec<&Path> {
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
#[derive(Debug, Clone)]
pub(crate) struct Reader {
    home: Option<PathBuf>,
    /// What the rules of the user and of the managed policy match their paths from.
    cwd: PathBuf,
    /// Where the imports of a project file may lead, symbolic links resolved.
    bounds: Vec<PathBuf>,
    excludes: Excludes,
    seen: HashSet<PathBuf>,
    files: Vec<Option<InstructionFile>>,
    /// The rules with `paths:` found so far, left for when a file they match is read.
    conditional: Vec<ConditionalRule>,
    warnings: Vec<String>,
}

/// A rule whose frontmatter has `paths:`: it loads when a file it matches is read. Its globs
/// read with the syntax of `.gitignore`, relative to `base`: the directory that holds the
/// `.claude` of a project rule, the working directory for one of the user or the managed policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConditionalRule {
    pub(crate) path: PathBuf,
    pub(crate) scope: Scope,
    pub(crate) base: PathBuf,
    pub(crate) globs: Vec<String>,
}

impl Reader {
    /// A reader of the files of `sources`. An import of a project or local file stays within the
    /// project and the user directories, symbolic links resolved.
    pub(crate) fn new(sources: &Sources<'_>) -> Self {
        let bounds = std::iter::once(project_root(sources.cwd))
            .chain(sources.group)
            .chain(sources.user_dirs.iter().copied())
            .chain(sources.additional.iter().copied())
            .filter_map(|dir| dir.canonicalize().ok())
            .collect();
        let mut warnings = Vec::new();
        let excludes = Excludes::new(sources.excludes, &mut warnings);
        Self {
            home: sources.home.map(Path::to_path_buf),
            cwd: sources.cwd.to_path_buf(),
            bounds,
            excludes,
            seen: HashSet::new(),
            files: Vec::new(),
            conditional: Vec::new(),
            warnings,
        }
    }

    pub(crate) fn read(&mut self, path: &Path, scope: Scope, depth: usize) {
        self.read_file(path, scope, depth, None, None);
    }

    /// The files of one level of the project: `AGENTS.md`, `CLAUDE.md`, `.claude/CLAUDE.md`, the
    /// rules of `.claude/rules`, then `CLAUDE.local.md`.
    pub(crate) fn project_level(&mut self, dir: &Path) {
        self.read(&dir.join("AGENTS.md"), Scope::Project, 0);
        self.read(&dir.join("CLAUDE.md"), Scope::Project, 0);
        self.read(&dir.join(".claude").join("CLAUDE.md"), Scope::Project, 0);
        self.rules(&dir.join(".claude").join("rules"), Scope::Project);
        self.read(&dir.join("CLAUDE.local.md"), Scope::Local, 0);
    }

    /// The files of a directory of `--add-dir`, as Claude Code reads them: no `AGENTS.md`.
    pub(crate) fn additional_level(&mut self, dir: &Path) {
        self.read(&dir.join("CLAUDE.md"), Scope::Project, 0);
        self.read(&dir.join(".claude").join("CLAUDE.md"), Scope::Project, 0);
        self.rules(&dir.join(".claude").join("rules"), Scope::Project);
        self.read(&dir.join("CLAUDE.local.md"), Scope::Local, 0);
    }

    /// The files read since the last call, in order.
    pub(crate) fn take_files(&mut self) -> Vec<InstructionFile> {
        std::mem::take(&mut self.files)
            .into_iter()
            .flatten()
            .collect()
    }

    /// The rules with `paths:` found since the last call.
    pub(crate) fn take_conditional(&mut self) -> Vec<ConditionalRule> {
        std::mem::take(&mut self.conditional)
    }

    /// Counts `path` as delivered: it is not read again.
    pub(crate) fn unmark(&mut self, path: &Path) {
        self.seen
            .remove(&path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    }

    pub(crate) fn mark(&mut self, path: &Path) {
        self.seen
            .insert(path.canonicalize().unwrap_or_else(|_| path.to_path_buf()));
    }

    /// Reads `path` and its imports. A rule (`rule_base` is the directory its globs start from)
    /// with `paths:` in its frontmatter is left for later. `parent` imports it.
    fn read_file(
        &mut self,
        path: &Path,
        scope: Scope,
        depth: usize,
        rule_base: Option<&Path>,
        parent: Option<&Path>,
    ) {
        if !path.is_file() || (scope.excludable() && self.excludes.excludes(path)) {
            return;
        }
        // A file reached twice (an import cycle, `~/.claude/CLAUDE.md` read as a project file when
        // the working directory is the home) is read once.
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if self.seen.contains(&key) {
            return;
        }
        let Some(raw) = read_bounded(path) else {
            return;
        };
        let (header, body) = frontmatter(&raw);
        if let Some(base) = rule_base
            && let Some(globs) = header.and_then(conditional_paths)
        {
            self.conditional.push(ConditionalRule {
                path: path.to_path_buf(),
                scope,
                base: base.to_path_buf(),
                globs,
            });
            return;
        }
        self.seen.insert(key);
        let content = without_comments(body);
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
            parent: parent.map(Path::to_path_buf),
        }));
        if depth >= MAX_IMPORT_DEPTH {
            return;
        }
        for import in imports(content) {
            let target = self.resolve(&import, base);
            if scope.bounded() && !self.within_bounds(&target, &import, path) {
                continue;
            }
            self.read_file(&target, scope, depth + 1, None, Some(path));
        }
    }

    /// The `.md` files of a rules directory and of its subdirectories, by name, that hold no
    /// `paths:`.
    fn rules(&mut self, dir: &Path, scope: Scope) {
        let base = match scope {
            Scope::Project => dir
                .parent()
                .and_then(Path::parent)
                .map_or_else(|| self.cwd.clone(), Path::to_path_buf),
            _ => self.cwd.clone(),
        };
        let mut visited = HashSet::new();
        self.rules_in(dir, scope, &base, 0, &mut visited);
    }

    fn rules_in(
        &mut self,
        dir: &Path,
        scope: Scope,
        base: &Path,
        depth: usize,
        visited: &mut HashSet<PathBuf>,
    ) {
        let Ok(real) = dir.canonicalize() else {
            return;
        };
        if depth > MAX_RULES_DEPTH || !visited.insert(real) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                self.rules_in(&path, scope, base, depth + 1, visited);
            } else if path.extension().is_some_and(|ext| ext == "md") {
                self.read_file(&path, scope, 0, Some(base), None);
            }
        }
    }

    /// The index of the auto memory: no import, cut as Claude Code cuts it.
    fn index(&mut self, path: &Path) {
        let Some(raw) = read_bounded(path) else {
            return;
        };
        let content = without_comments(frontmatter(&raw).1);
        if content.trim().is_empty() {
            return;
        }
        self.files.push(Some(InstructionFile {
            path: path.to_path_buf(),
            scope: Scope::AutoMem,
            content: bounded_index(&content),
            parent: None,
        }));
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

/// The YAML frontmatter of `text`, between a first line `---` and the next `---`, and what follows
/// it; no frontmatter leaves the text whole.
pub(crate) fn frontmatter(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (None, text);
    };
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return (Some(&rest[..at]), &rest[at + line.len()..]);
        }
        at += line.len();
    }
    (None, text)
}

/// The globs of the `paths:` of a frontmatter, as Claude Code reads them: one string of patterns
/// separated by commas outside braces, or a list, a trailing `/**` dropped. `None` when there is
/// none, or when each one matches everything (`**`): the rule then always loads.
fn conditional_paths(header: &str) -> Option<Vec<String>> {
    let mut lines = header.lines();
    let first = lines.find_map(|line| line.strip_prefix("paths:"))?.trim();
    let mut found = Vec::new();
    if first.is_empty() {
        for line in lines {
            let Some(item) = line.trim_start().strip_prefix('-') else {
                if line.trim().is_empty() || line.starts_with([' ', '\t']) {
                    continue;
                }
                break;
            };
            found.extend(split_patterns(unquote(item.trim())));
        }
    } else if let Some(flow) = first
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        found.extend(
            flow.split(',')
                .flat_map(|item| split_patterns(unquote(item.trim()))),
        );
    } else {
        found.extend(split_patterns(unquote(first)));
    }
    let globs = found
        .into_iter()
        .map(|glob| glob.strip_suffix("/**").map(str::to_owned).unwrap_or(glob))
        .filter(|glob| !glob.is_empty())
        .collect::<Vec<_>>();
    (!globs.iter().all(|glob| glob == "**")).then_some(globs)
}

pub(crate) fn unquote(text: &str) -> &str {
    let quoted = |quote| {
        text.strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
    };
    quoted('"').or_else(|| quoted('\'')).unwrap_or(text)
}

/// `a, {b,c}/d` as `a` and `{b,c}/d`: commas inside braces belong to the pattern.
fn split_patterns(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                found.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(ch);
    }
    found.push(current);
    found
        .into_iter()
        .map(|pattern| pattern.trim().to_owned())
        .filter(|pattern| !pattern.is_empty())
        .collect()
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
            self.load_with(cwd, &[], None)
        }

        fn load_with(
            &self,
            cwd: &str,
            excludes: &[String],
            memory: Option<&AutoMemory>,
        ) -> Instructions {
            self.load_added(cwd, &[], excludes, memory)
        }

        fn load_added(
            &self,
            cwd: &str,
            added: &[&str],
            excludes: &[String],
            memory: Option<&AutoMemory>,
        ) -> Instructions {
            self.load_full(cwd, added, excludes, memory, None)
        }

        fn load_full(
            &self,
            cwd: &str,
            added: &[&str],
            excludes: &[String],
            memory: Option<&AutoMemory>,
            group: Option<&str>,
        ) -> Instructions {
            let group = group.map(|dir| self.path(dir));
            let added = added.iter().map(|dir| self.path(dir)).collect::<Vec<_>>();
            let additional = added.iter().map(PathBuf::as_path).collect::<Vec<_>>();
            let managed = self.path("etc/claude-code");
            let user_dirs = [self.path("home/.claude"), self.path("home/.config/tmrw")];
            let user_dirs = user_dirs.iter().map(PathBuf::as_path).collect::<Vec<_>>();
            let home = self.path("home");
            let cwd = self.path(cwd);
            Instructions::load(&Sources {
                managed: Some(&managed),
                user_dirs: &user_dirs,
                home: Some(&home),
                cwd: &cwd,
                additional: &additional,
                excludes,
                memory,
                group: group.as_deref(),
            })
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
    fn the_folder_of_the_group_comes_between_the_user_and_the_project_once() {
        let tree = Tree::new();
        tree.repo("ws/dev/app");
        tree.file("home/.claude/CLAUDE.md", "user");
        tree.file("ws/dev/CLAUDE.md", "group");
        tree.file("ws/dev/app/CLAUDE.md", "project");

        let loaded = tree.load_full("ws/dev/app", &[], &[], None, Some("ws/dev"));
        assert_eq!(contents(&loaded), ["user", "group", "project"]);
        let at_group = tree.load_full("ws/dev", &[], &[], None, Some("ws/dev"));
        assert_eq!(contents(&at_group), ["user", "group"]);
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
        assert!(
            text.starts_with("<system-reminder>\nCodebase and user instructions are shown below.")
        );
        assert!(text.ends_with("use cargo\n</system-reminder>"));
        assert!(Instructions::is_context(&text));
        assert!(!Instructions::is_context("fix the bug"));
        assert_eq!(tree.load("p").render().unwrap(), text, "stable");
    }

    #[test]
    fn each_level_reads_like_claude_code_2_1_330() {
        let tree = Tree::new();
        tree.repo("repo");
        tree.file("etc/claude-code/CLAUDE.md", "managed");
        tree.file("etc/claude-code/.claude/rules/m.md", "managed rule");
        tree.file("home/.claude/CLAUDE.md", "user");
        tree.file("home/.claude/rules/b.md", "user rule b");
        tree.file("home/.claude/rules/a/z.md", "user rule a/z");
        tree.file("home/.claude/rules/c.txt", "not a rule");
        tree.file(
            "home/.claude/rules/cond.md",
            "---\npaths: src/**/*.rs\n---\nuser conditional",
        );
        tree.file("repo/CLAUDE.md", "project");
        tree.file("repo/CLAUDE.local.md", "local");
        tree.file("repo/.claude/CLAUDE.md", "dot-claude");
        tree.file(
            "repo/.claude/rules/p.md",
            "---\ndescription: x\n---\nproject rule",
        );
        tree.file(
            "repo/.claude/rules/pc.md",
            "---\npaths:\n  - \"deep/**\"\n---\nproject conditional",
        );
        tree.file("repo/app/CLAUDE.local.md", "app local");

        let loaded = tree.load("repo/app");

        assert_eq!(
            contents(&loaded),
            [
                "managed",
                "managed rule",
                "user",
                "user rule a/z",
                "user rule b",
                "project",
                "dot-claude",
                "project rule",
                "local",
                "app local"
            ]
        );
        let scopes = loaded
            .files
            .iter()
            .map(|file| file.scope)
            .collect::<Vec<_>>();
        assert_eq!(scopes[0], Scope::Managed);
        assert_eq!(scopes[8], Scope::Local);
        let text = loaded.render().unwrap();
        assert!(text.contains(&format!(
            "Contents of {} (organization-managed policy instructions):\n\nmanaged",
            tree.path("etc/claude-code/CLAUDE.md").display()
        )));
        assert!(text.contains(&format!(
            "Contents of {} (user's private project instructions, not checked in):\n\nlocal",
            tree.path("repo/CLAUDE.local.md").display()
        )));
    }

    #[test]
    fn an_added_directory_gives_its_files_after_the_project_without_agents_md() {
        let tree = Tree::new();
        tree.repo("project");
        tree.file("project/CLAUDE.md", "project");
        tree.file("shared/AGENTS.md", "not read");
        tree.file("shared/CLAUDE.md", "shared @notes.md");
        tree.file("shared/notes.md", "imported");
        tree.file("shared/.claude/CLAUDE.md", "dot claude");
        tree.file("shared/.claude/rules/style.md", "rule");
        tree.file("shared/CLAUDE.local.md", "local");
        let instructions = tree.load_added("project", &["shared"], &[], None);
        assert_eq!(
            contents(&instructions),
            [
                "project",
                "shared @notes.md",
                "imported",
                "dot claude",
                "rule",
                "local"
            ]
        );
        assert!(instructions.warnings().is_empty());
        assert_eq!(contents(&tree.load("project")), ["project"]);
    }

    #[test]
    fn a_local_file_imports_within_the_project_only() {
        let tree = Tree::new();
        tree.repo("repo");
        tree.file("outside/x.md", "outside");
        tree.file("repo/notes.md", "notes");
        tree.file("repo/CLAUDE.local.md", "@notes.md @../outside/x.md");

        let loaded = tree.load("repo");

        assert_eq!(contents(&loaded), ["@notes.md @../outside/x.md", "notes"]);
        assert_eq!(loaded.warnings().len(), 1);
    }

    #[test]
    fn excluded_files_and_their_imports_are_left_out_but_not_the_managed_ones() {
        let tree = Tree::new();
        tree.repo("repo");
        tree.file("etc/claude-code/CLAUDE.md", "managed");
        tree.file("home/.claude/CLAUDE.md", "user");
        tree.file("repo/CLAUDE.md", "project @inc.md");
        tree.file("repo/inc.md", "imported");
        tree.file("repo/.claude/rules/r.md", "rule");
        tree.file("repo/pkg/CLAUDE.md", "pkg");
        let excludes = [
            "**/repo/CLAUDE.md".to_owned(),
            "**/.claude/rules/**".to_owned(),
            "**/etc/claude-code/CLAUDE.md".to_owned(),
            "[".to_owned(),
        ];

        let loaded = tree.load_with("repo/pkg", &excludes, None);

        assert_eq!(contents(&loaded), ["managed", "user", "pkg"]);
        assert_eq!(loaded.warnings().len(), 1, "{:?}", loaded.warnings());
        // `*` stays within a directory: nothing is left out.
        let one = ["*/CLAUDE.md".to_owned()];
        assert_eq!(tree.load_with("repo/pkg", &one, None).files.len(), 6);
    }

    #[test]
    fn the_memory_index_comes_last_and_the_guidance_follows_the_files() {
        let tree = Tree::new();
        tree.repo("repo");
        tree.file("repo/CLAUDE.md", "project");
        let memory = AutoMemory::open(tree.path("mem")).unwrap();
        let index = tree.file("mem/MEMORY.md", "<!-- hidden -->\n- [a](a.md) — note\n");
        tree.file("mem/a.md", "a topic, read on demand");

        let loaded = tree.load_with("repo", &[], Some(&memory));

        assert_eq!(contents(&loaded), ["project", "- [a](a.md) — note"]);
        let text = loaded.render().unwrap();
        assert!(text.ends_with(&format!(
            "Contents of {} (user's auto-memory, persists across conversations):\n\n- [a](a.md) \
             — note\n\n{}\n</system-reminder>",
            index.display(),
            memory.guidance()
        )));
        assert!(Instructions::is_context(&text));
    }

    #[test]
    fn the_guidance_alone_is_a_context_message() {
        let tree = Tree::new();
        let memory = AutoMemory::open(tree.path("mem")).unwrap();

        let loaded = tree.load_with("p", &[], Some(&memory));

        assert!(!loaded.is_empty());
        let text = loaded.render().unwrap();
        assert_eq!(
            text,
            format!(
                "<system-reminder>\n{}\n</system-reminder>",
                memory.guidance()
            )
        );
        assert!(Instructions::is_context(&text));
        assert!(!Instructions::is_context(&memory.guidance()));
    }

    #[test]
    fn the_frame_of_older_versions_is_still_a_context_message() {
        assert!(Instructions::is_context(
            "<system-reminder>\nAs you answer the user's questions, you can use the following \
             context:\n# claudeMd\nrules\n</system-reminder>"
        ));
        assert!(!Instructions::is_context(
            "<system-reminder>\nPlan mode is active"
        ));
    }

    #[test]
    fn paths_read_as_claude_code_reads_them() {
        let paths = |header: &str| conditional_paths(header);
        assert_eq!(
            paths("paths: src/**/*.{ts,tsx}, lib/**"),
            Some(vec!["src/**/*.{ts,tsx}".to_owned(), "lib".to_owned()])
        );
        assert_eq!(
            paths("name: x\npaths:\n  - \"a/*.rs\"\n  - 'b'\nother: y"),
            Some(vec!["a/*.rs".to_owned(), "b".to_owned()])
        );
        assert_eq!(
            paths("paths: [\"a\", b]"),
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
        assert_eq!(paths("paths: \"**\""), None);
        assert_eq!(paths("description: no paths"), None);
        assert_eq!(
            frontmatter("---\na: b\n---\nbody"),
            (Some("a: b\n"), "body")
        );
        assert_eq!(
            frontmatter("---\nnever closed"),
            (None, "---\nnever closed")
        );
    }
}
