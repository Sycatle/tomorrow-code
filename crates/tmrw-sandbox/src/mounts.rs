//! The `bwrap` arguments that confine a command: a read-only view of the host, writable roots,
//! hidden or read-only carve-outs, and no network but the proxy relay.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::scope::FilesystemScope;

/// What the arguments need besides the scope.
pub(crate) struct Layout<'a> {
    /// Private directory holding the proxy socket and the helper.
    pub runtime: &'a Path,
    /// The helper executable, mounted at `runtime/helper`.
    pub helper: &'a Path,
}

/// Empty files `bwrap` creates on the host to mount over a protected path that does not exist
/// yet. Dropping them removes the ones still empty, so that nothing is left in the project when
/// the command ends, fails or is cancelled.
#[derive(Default)]
pub(crate) struct Stubs(Vec<PathBuf>);

impl Stubs {
    #[cfg(test)]
    pub fn as_slice(&self) -> &[PathBuf] {
        &self.0
    }
}

impl Drop for Stubs {
    fn drop(&mut self) {
        for stub in &self.0 {
            if is_empty_file(stub) {
                let _ = std::fs::remove_file(stub);
            }
        }
    }
}

pub(crate) struct Plan {
    pub args: Vec<OsString>,
    pub stubs: Stubs,
}

impl Plan {
    pub fn build(scope: &FilesystemScope, layout: &Layout) -> Self {
        let mut plan = Self {
            args: Vec::new(),
            stubs: Stubs::default(),
        };
        plan.isolate_namespaces();
        plan.mount_root(scope);
        if scope.isolated {
            let roots = writable_roots(scope);
            plan.mask_reads(scope);
            plan.bind_writable(&roots);
            plan.hide_reads_in_roots(scope, &roots);
            plan.protect_writes(scope, &roots);
        }
        plan.mount_runtime(scope, layout);
        // Last, so that no writable bind brings a credential back.
        for (real, copy) in &scope.masked_files {
            plan.args
                .extend(["--ro-bind-try".into(), copy.into(), real.into()]);
        }
        plan
    }

    fn isolate_namespaces(&mut self) {
        self.args.extend(
            [
                "--die-with-parent",
                "--new-session",
                "--unshare-user",
                "--unshare-pid",
                "--unshare-ipc",
                "--unshare-net",
            ]
            .map(OsString::from),
        );
    }

    fn mount_root(&mut self, scope: &FilesystemScope) {
        let root = if scope.isolated {
            "--ro-bind"
        } else {
            "--bind"
        };
        self.args.extend([root.into(), "/".into(), "/".into()]);
        self.args
            .extend(["--dev", "/dev", "--proc", "/proc"].map(OsString::from));
    }

    fn mask_reads(&mut self, scope: &FilesystemScope) {
        for (path, hide) in read_masks(scope) {
            match hide {
                true => self.hide(&path),
                false => self.bind("--ro-bind-try", &path),
            }
        }
    }

    fn bind_writable(&mut self, roots: &[PathBuf]) {
        for path in roots {
            self.bind("--bind-try", path);
        }
    }

    /// A read-denied path inside a writable root: the bind of the root brought it back.
    fn hide_reads_in_roots(&mut self, scope: &FilesystemScope, roots: &[PathBuf]) {
        for path in existing(&scope.deny_read) {
            if roots
                .iter()
                .any(|root| path.starts_with(root) && path != *root)
            {
                self.hide(&path);
            }
        }
    }

    fn protect_writes(&mut self, scope: &FilesystemScope, roots: &[PathBuf]) {
        let denied: Vec<&PathBuf> = scope
            .deny_write
            .iter()
            .chain(scope.protected.iter())
            .collect();
        for &path in &denied {
            if !roots.iter().any(|root| path.starts_with(root)) {
                continue;
            }
            match path.canonicalize().ok() {
                // An empty file may be the stub of a concurrent command, removed when it ends:
                // `/dev/null` is mounted over it rather than binding a source that may vanish.
                Some(real) if is_empty_file(&real) => {
                    self.args
                        .extend(["--ro-bind".into(), "/dev/null".into(), real.into()])
                }
                Some(real) => self.bind("--ro-bind-try", &real),
                // Mounting `/dev/null` there keeps a command from creating the path. The
                // directory it lives in must exist, or `bwrap` would create that one too.
                // Under a read-only directory, a missing path is protected already, and `bwrap`
                // could not create its mount point there.
                None if Self::under_read_only(path, &denied, roots) => {}
                None if path.parent().is_some_and(Path::is_dir) => {
                    self.args
                        .extend(["--ro-bind".into(), "/dev/null".into(), path.into()]);
                    self.stubs.0.push(path.clone());
                }
                None => {}
            }
        }
    }

    /// Whether a directory of `denied` holds `path` with no writable root between them.
    fn under_read_only(path: &Path, denied: &[&PathBuf], roots: &[PathBuf]) -> bool {
        denied.iter().any(|dir| {
            path != dir.as_path()
                && path.starts_with(dir)
                && dir.is_dir()
                && !roots
                    .iter()
                    .any(|root| root.starts_with(dir) && path.starts_with(root))
        })
    }

    fn mount_runtime(&mut self, scope: &FilesystemScope, layout: &Layout) {
        // The runtime directory is read-only: connecting to the socket needs no write access.
        self.bind("--ro-bind-try", layout.runtime);
        self.args.extend([
            "--ro-bind".into(),
            layout.helper.into(),
            layout.runtime.join("helper").into(),
            "--chdir".into(),
            scope.cwd.clone().into(),
        ]);
    }

    /// Binds a host path onto itself. `flag` is a `-try` variant: a path removed since the plan
    /// was built is skipped by `bwrap` instead of failing the command.
    fn bind(&mut self, flag: &str, path: &Path) {
        self.args.extend([flag.into(), path.into(), path.into()]);
    }

    fn hide(&mut self, path: &Path) {
        match path.is_dir() {
            true => self.args.extend(["--tmpfs".into(), path.into()]),
            false => self
                .args
                .extend(["--ro-bind".into(), "/dev/null".into(), path.into()]),
        }
    }
}

/// The working directory, the directories added to the session, the temporary directories and
/// `allowWrite`, as existing real paths.
fn writable_roots(scope: &FilesystemScope) -> Vec<PathBuf> {
    // A relative `TMPDIR` would not name the same directory in the sandbox.
    let temporary = [
        scope.slash_tmp.then_some(PathBuf::from("/tmp")),
        std::env::var_os("TMPDIR")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && scope.tmpdir),
    ];
    let mut roots = Vec::<PathBuf>::new();
    let temporary = temporary.into_iter().flatten().filter(|_| scope.temporary);
    let candidates = [scope.cwd.clone()]
        .into_iter()
        .filter(|_| scope.cwd_writable)
        .chain(scope.write_roots.iter().cloned())
        .chain(scope.allow_write.iter().cloned())
        .chain(temporary);
    for path in candidates {
        if let Ok(real) = path.canonicalize()
            && real.is_dir()
            && !roots.contains(&real)
        {
            roots.push(real);
        }
    }
    roots
}

/// `denyRead` and `allowRead` entries, narrowest last, so that the narrower rule wins. `true`
/// hides the path. An allow is ordered before a deny of the same depth: the deny holds.
fn read_masks(scope: &FilesystemScope) -> Vec<(PathBuf, bool)> {
    let mut masks = existing(&scope.deny_read)
        .into_iter()
        .map(|path| (path, true))
        .chain(
            existing(&scope.allow_read)
                .into_iter()
                .map(|path| (path, false)),
        )
        .collect::<Vec<_>>();
    masks.sort_by_key(|(path, hide)| (path.components().count(), *hide));
    masks
}

fn is_empty_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == 0)
}

fn existing(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protected::ProtectedPaths;

    #[test]
    fn mounts_make_the_root_read_only_and_bind_the_writable_roots() {
        let cwd = tempfile::tempdir().unwrap();
        let cwd_path = cwd.path().canonicalize().unwrap();
        std::fs::write(cwd_path.join(".env"), "").unwrap();
        let mut scope = FilesystemScope::new(cwd_path.clone()).unwrap();
        scope.protected =
            ProtectedPaths::only(vec![cwd_path.join(".env"), cwd_path.join(".claude")]);
        let runtime = tempfile::tempdir().unwrap();
        let layout = Layout {
            runtime: runtime.path(),
            helper: Path::new("/usr/bin/true"),
        };
        let plan = Plan::build(&scope, &layout);
        let args = plan
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let has = |sequence: &[&str]| args.windows(sequence.len()).any(|w| w == sequence);
        let path = cwd_path.to_string_lossy();
        assert!(has(&["--ro-bind", "/", "/"]));
        assert!(has(&["--unshare-net"]));
        assert!(has(&["--bind-try", &path, &path]));
        assert!(has(&["--ro-bind", "/dev/null", &format!("{path}/.env")]));
        // `.claude` does not exist: it is mounted over so that a command cannot create it.
        assert!(has(&["--ro-bind", "/dev/null", &format!("{path}/.claude")]));
        assert_eq!(plan.stubs.as_slice(), [cwd_path.join(".claude")]);
        // The protected paths come after the bind of the working directory.
        let bind_at = args.iter().position(|arg| arg == "--bind-try").unwrap();
        let env_at = args
            .iter()
            .position(|arg| *arg == format!("{path}/.env"))
            .unwrap();
        assert!(bind_at < env_at);

        scope.isolated = false;
        let plan = Plan::build(&scope, &layout);
        assert!(plan.args.iter().any(|arg| arg == "--bind"));
        assert!(plan.stubs.as_slice().is_empty());
    }

    #[test]
    fn a_stub_left_by_a_concurrent_command_is_never_a_bind_source() {
        let cwd = tempfile::tempdir().unwrap();
        let cwd_path = cwd.path().canonicalize().unwrap();
        std::fs::write(cwd_path.join(".claude"), "").unwrap();
        let mut scope = FilesystemScope::new(cwd_path.clone()).unwrap();
        scope.protected = ProtectedPaths::only(vec![cwd_path.join(".claude")]);
        let runtime = tempfile::tempdir().unwrap();
        let layout = Layout {
            runtime: runtime.path(),
            helper: Path::new("/usr/bin/true"),
        };
        let plan = Plan::build(&scope, &layout);
        assert!(
            plan.stubs.as_slice().is_empty(),
            "the stub is not ours to remove"
        );
        let args = plan
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let claude = format!("{}/.claude", cwd_path.display());
        assert!(
            args.windows(3)
                .any(|w| w == ["--ro-bind", "/dev/null", claude.as_str()])
        );
        assert!(
            !args
                .windows(2)
                .any(|w| w[0].ends_with("bind-try") && w[1] == claude)
        );
        // Every other source is skipped by `bwrap` if it disappears.
        assert!(!args.windows(2).any(|w| w[0] == "--bind"));
    }

    #[test]
    fn dropping_the_stubs_removes_the_empty_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let (empty, written) = (dir.path().join("empty"), dir.path().join("written"));
        std::fs::write(&empty, "").unwrap();
        std::fs::write(&written, "data").unwrap();
        drop(Stubs(vec![
            empty.clone(),
            written.clone(),
            dir.path().join("missing"),
        ]));
        assert!(!empty.exists());
        assert!(written.exists());
    }

    #[test]
    fn a_session_in_a_worktree_writes_there_and_in_the_git_directory_only() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        let worktree = repo.join(".claude/worktrees/w");
        std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        std::fs::write(repo.join(".git/config"), "").unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".env"), "").unwrap();
        let scope = FilesystemScope::new(repo.clone())
            .unwrap()
            .in_worktree(&crate::Worktree::new(&worktree, &repo.join(".git")).unwrap());
        let runtime = tempfile::tempdir().unwrap();
        let layout = Layout {
            runtime: runtime.path(),
            helper: Path::new("/usr/bin/true"),
        };
        let args = Plan::build(&scope, &layout)
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let has = |sequence: &[&str]| args.windows(sequence.len()).any(|w| w == sequence);
        let at = |path: PathBuf| path.to_string_lossy().into_owned();
        let (repo_s, tree, git) = (
            at(repo.clone()),
            at(worktree.clone()),
            at(repo.join(".git")),
        );

        assert!(has(&["--bind-try", &tree, &tree]));
        assert!(has(&["--bind-try", &git, &git]));
        assert!(
            !has(&["--bind-try", &repo_s, &repo_s]),
            "the launch directory"
        );
        let hooks = at(repo.join(".git/hooks"));
        assert!(has(&["--ro-bind-try", &hooks, &hooks]));
        let env = at(worktree.join(".env"));
        assert!(has(&["--ro-bind", "/dev/null", &env]));
        assert!(has(&["--chdir", &tree]));
    }
}
