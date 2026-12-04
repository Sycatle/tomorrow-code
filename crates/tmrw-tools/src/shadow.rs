//! The shadow git: a repository of tmrw's own that snapshots the project's files, so that a turn
//! can be shown as a diff and taken back.
//!
//! It never touches the user's git. Its `GIT_DIR` lives under tmrw's data directory, one per
//! project, and the project is only its `GIT_WORK_TREE`: the user's `.git`, index and config are
//! not read or written, while the `.gitignore` files of the project still say what is left out. On
//! top of them, the shadow git leaves out what is never worth a snapshot: dependencies and build
//! output ([`DEFAULT_EXCLUDES`], in the `info/exclude` of its own `GIT_DIR`) and the files bigger
//! than a limit.

use std::fmt;
use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use fs4::{FileExt, TryLockError};

/// Why the shadow git could not do what was asked: git is missing, or refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowError(String);

impl ShadowError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ShadowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ShadowError {}

/// What `git` is run with, whatever the user's configuration says: no hooks, no signing, no line
/// ending conversion, and a file name always printed as it is.
const FIXED_CONFIG: [&str; 16] = [
    "-c",
    "core.autocrlf=false",
    "-c",
    "core.quotepath=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "gc.auto=0",
    "-c",
    "commit.gpgsign=false",
    "-c",
    "user.name=tmrw",
    "-c",
    "user.email=tmrw@localhost",
];

/// Variables that would make git read another repository than the shadow one.
const INHERITED: [&str; 7] = [
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
];

/// What the shadow git leaves out whatever the `.gitignore` of the project says: dependencies and
/// build output, which are big, change by the thousand and are made again by a command. Written
/// to the `info/exclude` of the shadow `GIT_DIR`, never to the project.
const DEFAULT_EXCLUDES: &str = "# Written by tmrw: what a snapshot never holds.\n\
node_modules/\n\
target/\n\
.venv/\n\
dist/\n\
build/\n\
.next/\n\
__pycache__/\n";

/// A file bigger than this (bytes) is not part of a snapshot: a database, an archive or a
/// video is not what a turn edits, and hashing it at each turn would stall the snapshot.
const MAX_FILE_SIZE: u64 = 2 * 1024 * 1024;

/// In the shadow `GIT_DIR`: the patterns of the files over the size limit, as of the last snapshot.
/// Git reads it as `core.excludesFile`.
const LARGE_FILES: &str = "tmrw-large-files";

/// In the shadow `GIT_DIR`: the lock that the sessions and the processes of one project take
/// while they use the shadow index.
const LOCK: &str = "tmrw.lock";

/// In the shadow `GIT_DIR`: left by a `gc` that failed on unreadable objects, so that none is
/// tried again on the same repository.
const GC_FAILED: &str = "tmrw-gc-failed";

/// Loose objects above which a snapshot packs the repository (git's own `gc.auto` is off).
const GC_LOOSE_OBJECTS: u64 = 6700;

/// How long an operation waits for the lock of the project before it gives up.
const LOCK_TIMEOUT: Duration = Duration::from_secs(120);

/// Which global gitignore of the user the shadow git honours.
#[derive(Debug, Clone, Default)]
enum GlobalIgnore {
    #[default]
    None,
    File(PathBuf),
    /// The one git itself would read: `core.excludesFile`, else `$XDG_CONFIG_HOME/git/ignore`.
    /// Looked up at the first snapshot, not at startup.
    Git(OnceLock<Option<PathBuf>>),
}

/// A tree of the shadow repository: the files of the project at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowTree(String);

/// The shadow repository of one project. Nothing is created until the first snapshot.
#[derive(Debug, Clone)]
pub struct ShadowRepo {
    git_dir: PathBuf,
    work_tree: PathBuf,
    max_file_size: u64,
    global_ignore: GlobalIgnore,
}

impl ShadowRepo {
    pub fn new(git_dir: PathBuf, work_tree: PathBuf) -> Self {
        Self {
            git_dir,
            work_tree,
            max_file_size: MAX_FILE_SIZE,
            global_ignore: GlobalIgnore::None,
        }
    }

    /// Leaves out what the global gitignore of the user (`core.excludesFile`) leaves out, as git
    /// would in the project. It is copied to the `info/exclude` of the shadow `GIT_DIR`, since the
    /// configuration of the user is not read.
    #[must_use]
    pub fn with_user_global_ignore(mut self) -> Self {
        self.global_ignore = GlobalIgnore::Git(OnceLock::new());
        self
    }

    /// [`Self::with_user_global_ignore`] with a file of one's choice.
    #[must_use]
    pub fn with_global_ignore(mut self, file: PathBuf) -> Self {
        self.global_ignore = GlobalIgnore::File(file);
        self
    }

    /// The size, in bytes, above which a file stays out of the snapshots.
    #[must_use]
    pub fn with_max_file_size(mut self, bytes: u64) -> Self {
        self.max_file_size = bytes;
        self
    }

    /// The shadow repository of `project` among those kept under `data_dir`: one directory per
    /// project, named after the project and a hash of its path.
    pub fn for_project(data_dir: &Path, project: &Path) -> Self {
        let name = project
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name: String = name
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
        let hash = project
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
            });
        Self::new(
            data_dir.join(format!("{name}-{hash:016x}")),
            project.to_path_buf(),
        )
    }

    /// Records the files of the project as they are now under `reference`, with `message`. The
    /// files the project's `.gitignore` leaves out are not part of it.
    ///
    /// # Errors
    /// Git is missing, or cannot read the project or write its repository.
    pub fn snapshot(&self, reference: &str, message: &str) -> Result<(), ShadowError> {
        self.locked(|| {
            let tree = self.current_tree()?;
            self.commit(&tree, reference, message)?;
            self.collect_garbage();
            Ok(())
        })
    }

    /// The commit the user's own repository has checked out (`HEAD`), when the project is one.
    /// The shadow git is not asked: this reads the project's `.git`.
    pub fn user_head(&self) -> Option<String> {
        let mut command = Command::new("git");
        command
            .args(["rev-parse", "--verify", "--quiet", "HEAD"])
            .current_dir(&self.work_tree)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        for variable in INHERITED {
            command.env_remove(variable);
        }
        let output = command
            .output()
            .ok()
            .filter(|output| output.status.success())?;
        let head = text(&output.stdout).trim().to_owned();
        (!head.is_empty()).then_some(head)
    }

    /// The message of the snapshot under `reference`.
    ///
    /// # Errors
    /// Git cannot read the repository.
    pub fn message(&self, reference: &str) -> Result<String, ShadowError> {
        self.run(&["log", "-1", "--format=%B", reference, "--"], None)
            .map(|out| text(&out).into_owned())
    }

    /// Packs the repository once it holds many loose objects: the alternates that point nowhere
    /// are dropped first, then `git gc` prunes what no snapshot reaches. A `gc` that fails (an
    /// unreadable object) is not tried again. Best effort: a snapshot never fails for it.
    fn collect_garbage(&self) {
        if self.git_dir.join(GC_FAILED).exists() {
            return;
        }
        let loose = self
            .run(&["count-objects", "-v"], None)
            .ok()
            .and_then(|out| {
                text(&out)
                    .lines()
                    .find_map(|line| line.strip_prefix("count: ")?.trim().parse::<u64>().ok())
            })
            .unwrap_or(0);
        if loose < GC_LOOSE_OBJECTS {
            return;
        }
        self.drop_orphan_alternates();
        if self.run(&["gc", "--quiet", "--prune=now"], None).is_err() {
            let _ = std::fs::write(self.git_dir.join(GC_FAILED), "");
        }
    }

    /// Removes from `objects/info/alternates` the directories that no longer exist.
    fn drop_orphan_alternates(&self) {
        let file = self.git_dir.join("objects/info/alternates");
        let Ok(content) = std::fs::read_to_string(&file) else {
            return;
        };
        let kept: Vec<&str> = content
            .lines()
            .filter(|line| line.trim().is_empty() || Path::new(line.trim()).is_dir())
            .collect();
        if kept.len() == content.lines().count() {
            return;
        }
        if kept.iter().all(|line| line.trim().is_empty()) {
            let _ = std::fs::remove_file(&file);
        } else {
            let _ = std::fs::write(&file, kept.join("\n") + "\n");
        }
    }

    /// The tree of the files as they are now, the project's `.gitignore` honoured: what
    /// [`Self::patch`] compares.
    ///
    /// # Errors
    /// Git is missing, or cannot read the project or write its repository.
    pub fn tree(&self) -> Result<ShadowTree, ShadowError> {
        self.locked(|| self.current_tree().map(ShadowTree))
    }

    /// What changed from `from` to `to`, as git's unified diff, without renames.
    ///
    /// # Errors
    /// Git cannot read the repository.
    pub fn patch(&self, from: &ShadowTree, to: &ShadowTree) -> Result<String, ShadowError> {
        let patch = self.run(
            &[
                "diff-tree",
                "-r",
                "-p",
                "--no-renames",
                "--no-color",
                "--no-ext-diff",
                &from.0,
                &to.0,
            ],
            None,
        )?;
        Ok(text(&patch).into_owned())
    }

    /// The project the snapshots are of.
    pub fn work_tree(&self) -> &Path {
        &self.work_tree
    }

    /// Records `tree` as a commit under `reference`.
    fn commit(&self, tree: &str, reference: &str, message: &str) -> Result<(), ShadowError> {
        let commit = self.run(&["commit-tree", tree, "-m", message], None)?;
        self.run(&["update-ref", reference, text(&commit).trim()], None)?;
        Ok(())
    }

    /// The references under `prefix`, in the order of their names.
    ///
    /// # Errors
    /// Git cannot read the repository.
    pub fn references(&self, prefix: &str) -> Result<Vec<String>, ShadowError> {
        if !self.git_dir.join("HEAD").exists() {
            return Ok(Vec::new());
        }
        self.locked(|| {
            let out = self.run(
                &[
                    "for-each-ref",
                    "--sort=refname",
                    "--format=%(refname)",
                    prefix,
                ],
                None,
            )?;
            Ok(text(&out).lines().map(str::to_owned).collect())
        })
    }

    /// Drops `reference`.
    ///
    /// # Errors
    /// Git cannot write the repository.
    pub fn forget(&self, reference: &str) -> Result<(), ShadowError> {
        self.locked(|| self.run(&["update-ref", "-d", reference], None).map(drop))
    }

    /// Puts the files back as `reference` holds them: a file changed or deleted since comes back,
    /// a file created since goes. Returns the paths it touched. A file the snapshot left out
    /// (ignored) is left alone.
    ///
    /// The files as they are now are recorded under `keep_as` first, whatever it held before, so
    /// that what the restore takes away can be had back (`keep_as` may be `reference` itself).
    ///
    /// # Errors
    /// Git cannot read the repository, or a file cannot be put back. Nothing is put back when the
    /// files as they are cannot be recorded.
    pub fn restore(&self, reference: &str, keep_as: &str) -> Result<Vec<String>, ShadowError> {
        self.locked(|| {
            let target = self.tree_of(reference)?;
            let now = self.current_tree()?;
            self.commit(&now, keep_as, "tmrw snapshot before a restore")?;
            let mut created = Vec::new();
            let mut back = Vec::new();
            for change in self.changes(&target, &now)? {
                match change.kind {
                    Kind::Added => created.push(change.path),
                    Kind::Other => back.push(change.path),
                }
            }
            if !back.is_empty() {
                let paths = back
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join("\0");
                self.run(
                    &[
                        "checkout",
                        &target,
                        "--pathspec-from-file=-",
                        "--pathspec-file-nul",
                    ],
                    Some(paths.as_bytes()),
                )?;
            }
            for path in &created {
                self.remove(path)?;
            }
            Ok(back.into_iter().chain(created).collect())
        })
    }

    /// Puts the file `path` back as `reference` holds it; a file it does not hold goes.
    ///
    /// # Errors
    /// Git cannot read the repository, or the file cannot be put back.
    pub fn restore_file(&self, reference: &str, path: &str) -> Result<(), ShadowError> {
        self.locked(|| {
            let target = self.tree_of(reference)?;
            let held = self.run(&["ls-tree", "--name-only", &target, "--", path], None)?;
            if text(&held).trim().is_empty() {
                return self.remove(path);
            }
            self.run(&["checkout", &target, "--", path], None).map(drop)
        })
    }

    /// Takes `patch` back from the files: `git apply -R`, the context checked.
    ///
    /// # Errors
    /// The files no longer hold what the patch added.
    pub fn apply_reverse(&self, patch: &str) -> Result<(), ShadowError> {
        self.locked(|| {
            self.run(
                &["apply", "-R", "--whitespace=nowarn", "-"],
                Some(patch.as_bytes()),
            )
            .map(drop)
        })
    }

    /// What changed in the files since `reference`, as a unified diff; empty when nothing did.
    ///
    /// # Errors
    /// Git cannot read the repository.
    pub fn diff_since(&self, reference: &str) -> Result<String, ShadowError> {
        self.locked(|| {
            let target = self.tree_of(reference)?;
            let now = self.current_tree()?;
            let patch = self.run(
                &[
                    "diff-tree",
                    "-p",
                    "-r",
                    "--no-color",
                    "--no-ext-diff",
                    &target,
                    &now,
                ],
                None,
            )?;
            Ok(text(&patch).into_owned())
        })
    }

    /// What changed in the files from `from` to `to`, two snapshots, as a unified diff.
    ///
    /// # Errors
    /// Git cannot read the repository.
    pub fn diff_between(&self, from: &str, to: &str) -> Result<String, ShadowError> {
        self.locked(|| {
            let from = self.tree_of(from)?;
            let to = self.tree_of(to)?;
            let patch = self.run(
                &[
                    "diff-tree",
                    "-p",
                    "-r",
                    "--no-color",
                    "--no-ext-diff",
                    &from,
                    &to,
                ],
                None,
            )?;
            Ok(text(&patch).into_owned())
        })
    }

    /// Runs `work` holding the lock of the project: the shadow index and the work tree are used
    /// by one session, one process, at a time. Blocking: it belongs on a thread of its own.
    fn locked<T>(&self, work: impl FnOnce() -> Result<T, ShadowError>) -> Result<T, ShadowError> {
        self.private_dir()?;
        let path = self.git_dir.join(LOCK);
        let fail = |error: std::io::Error| {
            ShadowError::new(format!("cannot lock {}: {error}", path.display()))
        };
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(fail)?;
        let deadline = Instant::now() + LOCK_TIMEOUT;
        loop {
            match FileExt::try_lock(&file) {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(ShadowError::new(
                        "the shadow git of this project is in use by another session",
                    ));
                }
                Err(error) => return Err(fail(error.into())),
            }
        }
        // The lock goes with the file, once `work` is done.
        work()
    }

    /// The shadow `GIT_DIR` and the directories above it that tmrw creates, for the user alone:
    /// it holds a copy of the project.
    fn private_dir(&self) -> Result<(), ShadowError> {
        let fail = |error: std::io::Error| {
            ShadowError::new(format!("cannot create the shadow git: {error}"))
        };
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.git_dir)
            .map_err(fail)?;
        // One made before it was private.
        let mode = std::fs::metadata(&self.git_dir)
            .map_err(fail)?
            .permissions()
            .mode();
        if mode & 0o077 != 0 {
            std::fs::set_permissions(&self.git_dir, Permissions::from_mode(0o700)).map_err(fail)?;
        }
        Ok(())
    }

    fn tree_of(&self, reference: &str) -> Result<String, ShadowError> {
        let out = self.run(&["rev-parse", &format!("{reference}^{{tree}}")], None)?;
        Ok(text(&out).trim().to_owned())
    }

    /// The tree of the files now: the shadow index follows the work tree, then is written out.
    fn current_tree(&self) -> Result<String, ShadowError> {
        self.ensure_init()?;
        self.leave_out_large_files()?;
        self.run(&["add", "--all"], None)?;
        let out = self.run(&["write-tree"], None)?;
        Ok(text(&out).trim().to_owned())
    }

    fn changes(&self, from: &str, to: &str) -> Result<Vec<Change>, ShadowError> {
        let out = self.run(
            &[
                "diff-tree",
                "-r",
                "-z",
                "--no-renames",
                "--name-status",
                from,
                to,
            ],
            None,
        )?;
        let text = text(&out);
        let mut fields = text.split('\0').filter(|field| !field.is_empty());
        let mut changes = Vec::new();
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            let kind = if status == "A" {
                Kind::Added
            } else {
                Kind::Other
            };
            changes.push(Change {
                kind,
                path: path.to_owned(),
            });
        }
        Ok(changes)
    }

    /// Deletes a file the work tree gained, and the directories that it leaves empty.
    fn remove(&self, path: &str) -> Result<(), ShadowError> {
        let file = self.work_tree.join(path);
        std::fs::remove_file(&file)
            .or_else(|error| match error.kind() {
                std::io::ErrorKind::NotFound => Ok(()),
                _ => Err(error),
            })
            .map_err(|error| ShadowError::new(format!("cannot remove {path}: {error}")))?;
        let mut parent = file.parent();
        while let Some(dir) = parent.filter(|dir| *dir != self.work_tree) {
            if std::fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
        Ok(())
    }

    fn ensure_init(&self) -> Result<(), ShadowError> {
        if !self.git_dir.join("HEAD").exists() {
            self.private_dir()?;
            self.run(&["init", "--quiet", "--template="], None)?;
        }
        self.write_excludes()
    }

    /// Puts what the snapshots leave out in the `info/exclude` of the shadow repository, also in
    /// one made before it was so: [`DEFAULT_EXCLUDES`], then what the user's global gitignore and
    /// the `info/exclude` of the project leave out, which git would honour in the project and
    /// which the shadow git, with a configuration of its own, would not read.
    fn write_excludes(&self) -> Result<(), ShadowError> {
        let mut wanted = DEFAULT_EXCLUDES.to_owned();
        for (origin, file) in [
            (
                "the global gitignore of the user",
                self.global_ignore_file(),
            ),
            (
                "the info/exclude of the project",
                self.project_exclude_file(),
            ),
        ] {
            let Some(content) = file.and_then(|file| std::fs::read_to_string(file).ok()) else {
                continue;
            };
            if content.trim().is_empty() {
                continue;
            }
            wanted.push_str(&format!("# From {origin}:\n{content}"));
            if !content.ends_with('\n') {
                wanted.push('\n');
            }
        }
        let file = self.git_dir.join("info").join("exclude");
        if std::fs::read_to_string(&file).is_ok_and(|current| current == wanted) {
            return Ok(());
        }
        self.write(&file, &wanted)
    }

    fn global_ignore_file(&self) -> Option<PathBuf> {
        match &self.global_ignore {
            GlobalIgnore::None => None,
            GlobalIgnore::File(file) => Some(file.clone()),
            GlobalIgnore::Git(found) => found.get_or_init(user_global_ignore).clone(),
        }
    }

    /// The `info/exclude` of the project's own git, where `.git` is a directory or points to one
    /// (a linked worktree keeps it in its common directory).
    fn project_exclude_file(&self) -> Option<PathBuf> {
        let dot_git = self.work_tree.join(".git");
        let git_dir = if dot_git.is_dir() {
            dot_git
        } else {
            let pointer = std::fs::read_to_string(&dot_git).ok()?;
            let target = self
                .work_tree
                .join(pointer.trim().strip_prefix("gitdir:")?.trim());
            match std::fs::read_to_string(target.join("commondir")) {
                Ok(common) => target.join(common.trim()),
                Err(_) => target,
            }
        };
        Some(git_dir.join("info").join("exclude"))
    }

    /// Lists in `tmrw-large-files` the files the shadow index does not hold yet that are over the
    /// size limit, so that `git add` neither reads nor stores them. A file already in a snapshot
    /// stays in the next ones.
    fn leave_out_large_files(&self) -> Result<(), ShadowError> {
        // Without the list of the last time, which is what this one replaces.
        let untracked = self.run(
            &[
                "-c",
                "core.excludesFile=/dev/null",
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
            ],
            None,
        )?;
        let mut patterns = String::new();
        for path in text(&untracked).split('\0').filter(|path| !path.is_empty()) {
            let large = std::fs::symlink_metadata(self.work_tree.join(path))
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() > self.max_file_size);
            if large && !path.contains('\n') {
                patterns.push_str(&exclusion_of(path));
                patterns.push('\n');
            }
        }
        let file = self.git_dir.join(LARGE_FILES);
        if std::fs::read_to_string(&file).unwrap_or_default() == patterns {
            return Ok(());
        }
        self.write(&file, &patterns)
    }

    fn write(&self, file: &Path, content: &str) -> Result<(), ShadowError> {
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                ShadowError::new(format!("cannot write in the shadow git: {error}"))
            })?;
        }
        std::fs::write(file, content)
            .map_err(|error| ShadowError::new(format!("cannot write in the shadow git: {error}")))
    }

    fn run(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, ShadowError> {
        let mut command = Command::new("git");
        command
            .args(FIXED_CONFIG)
            .arg("-c")
            .arg(format!(
                "core.excludesFile={}",
                self.git_dir.join(LARGE_FILES).display()
            ))
            .args(args)
            .current_dir(&self.work_tree)
            .env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", &self.work_tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_LITERAL_PATHSPECS", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for variable in INHERITED {
            command.env_remove(variable);
        }
        let mut child = command
            .spawn()
            .map_err(|error| ShadowError::new(format!("cannot run git: {error}")))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin
                .write_all(input)
                .map_err(|error| ShadowError::new(format!("cannot write to git: {error}")))?;
        }
        let output = child
            .wait_with_output()
            .map_err(|error| ShadowError::new(format!("cannot run git: {error}")))?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(ShadowError::new(format!(
                "git {} failed: {}",
                args.iter()
                    .copied()
                    .find(|arg| !arg.starts_with('-') && !arg.contains('='))
                    .unwrap_or_default(),
                text(&output.stderr).trim()
            )))
        }
    }
}

/// The global gitignore git reads for the user: `core.excludesFile`, else
/// `$XDG_CONFIG_HOME/git/ignore` (`~/.config/git/ignore`).
fn user_global_ignore() -> Option<PathBuf> {
    let configured = Command::new("git")
        .args(["config", "--global", "--type=path", "core.excludesFile"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| text(&output.stdout).trim().to_owned())
        .filter(|path| !path.is_empty());
    if let Some(path) = configured {
        return Some(PathBuf::from(path));
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(config.join("git").join("ignore"))
}

fn text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

/// The line of an exclude file that leaves out exactly the file at `path` (from the work tree):
/// anchored, with what git reads as a pattern escaped.
fn exclusion_of(path: &str) -> String {
    let mut line = String::from("/");
    for ch in path.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[') {
            line.push('\\');
        }
        line.push(ch);
    }
    if line.ends_with(' ') {
        line.insert(line.len() - 1, '\\');
    }
    line
}

enum Kind {
    /// In the files now, not in the snapshot.
    Added,
    /// Changed or deleted since the snapshot.
    Other,
}

struct Change {
    kind: Kind,
    path: String,
}
