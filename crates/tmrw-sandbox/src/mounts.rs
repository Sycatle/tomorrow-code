//! The `bwrap` arguments that confine a command: a read-only view of the host, writable roots,
//! hidden or read-only carve-outs, and no network but the proxy relay.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::Config;

/// What the arguments need besides the config.
pub(crate) struct Layout<'a> {
    /// Private directory holding the proxy socket and the helper.
    pub runtime: &'a Path,
    /// The helper executable, mounted at `runtime/helper`.
    pub helper: &'a Path,
}

pub(crate) struct Plan {
    pub args: Vec<OsString>,
    /// Empty files `bwrap` creates on the host to mount over a protected path that does not
    /// exist yet. They are removed once the command ends.
    pub stubs: Vec<PathBuf>,
}

pub(crate) fn plan(config: &Config, layout: &Layout) -> Plan {
    let mut args = ["--die-with-parent", "--new-session", "--unshare-user"]
        .into_iter()
        .chain(["--unshare-pid", "--unshare-ipc", "--unshare-net"])
        .map(OsString::from)
        .collect::<Vec<_>>();
    let mut stubs = Vec::new();
    let root = if config.filesystem {
        "--ro-bind"
    } else {
        "--bind"
    };
    args.extend([root.into(), "/".into(), "/".into()]);
    args.extend(["--dev", "/dev", "--proc", "/proc"].map(OsString::from));

    if config.filesystem {
        let roots = writable_roots(config);
        for (path, hide) in read_masks(config) {
            match hide {
                true => hide_path(&mut args, &path),
                false => bind(&mut args, "--ro-bind", &path),
            }
        }
        for path in &roots {
            bind(&mut args, "--bind", path);
        }
        // A read-denied path inside a writable root: the bind of the root brought it back.
        for path in existing(&config.deny_read) {
            if roots
                .iter()
                .any(|root| path.starts_with(root) && path != *root)
            {
                hide_path(&mut args, &path);
            }
        }
        let denied = config.deny_write.iter().chain(&config.protected);
        for path in denied.filter_map(|path| absolute(path)) {
            if !roots.iter().any(|root| path.starts_with(root)) {
                continue;
            }
            match path.canonicalize() {
                Ok(real) => bind(&mut args, "--ro-bind", &real),
                // Mounting `/dev/null` there keeps a command from creating the path. The
                // directory it lives in must exist, or `bwrap` would create that one too.
                Err(_) if path.parent().is_some_and(Path::is_dir) => {
                    args.extend(["--ro-bind".into(), "/dev/null".into(), path.clone().into()]);
                    stubs.push(path);
                }
                Err(_) => {}
            }
        }
    }

    // The runtime directory is read-only: connecting to the socket needs no write access.
    bind(&mut args, "--ro-bind", layout.runtime);
    args.extend([
        "--ro-bind".into(),
        layout.helper.into(),
        layout.runtime.join("helper").into(),
        "--chdir".into(),
        config.cwd.clone().into(),
    ]);
    Plan { args, stubs }
}

fn bind(args: &mut Vec<OsString>, flag: &str, path: &Path) {
    args.extend([flag.into(), path.into(), path.into()]);
}

fn hide_path(args: &mut Vec<OsString>, path: &Path) {
    match path.is_dir() {
        true => args.extend(["--tmpfs".into(), path.into()]),
        false => args.extend(["--ro-bind".into(), "/dev/null".into(), path.into()]),
    }
}

/// The working directory, the directories added to the session, the temporary directories and
/// `allowWrite`, as existing real paths.
fn writable_roots(config: &Config) -> Vec<PathBuf> {
    let temporary = [
        Some(PathBuf::from("/tmp")),
        std::env::var_os("TMPDIR").map(PathBuf::from),
    ];
    let mut roots = Vec::<PathBuf>::new();
    let candidates = [config.cwd.clone()]
        .into_iter()
        .chain(config.write_roots.iter().cloned())
        .chain(config.allow_write.iter().cloned())
        .chain(temporary.into_iter().flatten());
    for path in candidates {
        if let Some(real) = absolute(&path).and_then(|path| path.canonicalize().ok())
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
fn read_masks(config: &Config) -> Vec<(PathBuf, bool)> {
    let mut masks = existing(&config.deny_read)
        .into_iter()
        .map(|path| (path, true))
        .chain(
            existing(&config.allow_read)
                .into_iter()
                .map(|path| (path, false)),
        )
        .collect::<Vec<_>>();
    masks.sort_by_key(|(path, hide)| (path.components().count(), *hide));
    masks
}

fn existing(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter_map(|path| absolute(path)?.canonicalize().ok())
        .collect()
}

fn absolute(path: &Path) -> Option<PathBuf> {
    path.is_absolute().then(|| path.to_path_buf())
}

/// Files and directories of the working directory that a command must not change, since
/// Claude Code or the shell would later run or load them with more rights than the sandbox: the
/// settings, hooks, MCP servers and `.env` files of the project, git hooks and config, and the
/// shell and editor startup files.
pub fn protected_paths(cwd: &Path, home: Option<&Path>, config_dir: Option<&Path>) -> Vec<PathBuf> {
    let names = [
        ".claude",
        ".tmrw",
        ".mcp.json",
        ".env",
        ".gitconfig",
        ".bashrc",
        ".bash_profile",
        ".zshrc",
        ".zprofile",
        ".profile",
        ".vscode",
        ".idea",
    ];
    let env_files = std::fs::read_dir(cwd)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| name.to_string_lossy().starts_with(".env."))
        .map(|name| cwd.join(name));
    let git = cwd.join(".git");
    let git_files = git
        .is_dir()
        .then(|| [git.join("hooks"), git.join("config")])
        .into_iter()
        .flatten();
    names
        .iter()
        .map(|name| cwd.join(name))
        .chain(env_files)
        .chain(git_files)
        .chain(config_dir.map(Path::to_path_buf))
        .chain(home.map(|home| home.join(".claude.json")))
        .collect()
}
