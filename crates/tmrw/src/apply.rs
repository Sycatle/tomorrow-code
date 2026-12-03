//! `tmrw apply`: replays in this checkout all the work of a session that ran in a git worktree of
//! the same repository, as `codex apply` does with the final diff of a task: the worktree, commits
//! and uncommitted files and new files alike, against the commit it was made from, through
//! `git apply --3way`. A session in direct mode has nothing to apply.

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::Args;
use tmrw_store::Journal;

use crate::remote::{REMOTE_BIN, Ssh};

#[derive(Debug, Args)]
pub struct ApplyArgs {
    /// The session to replay: its id, or the start of it; the latest session of this repository
    /// that has a diff when absent
    pub session: Option<String>,
    /// Replay the diff of a session of this host (`user@host`, as `tmrw remote add` knows it)
    /// instead of one of a local worktree; its checkout is at the same path as this one
    #[arg(long)]
    pub host: Option<String>,
    /// Print the binary diff of the session instead of applying it (what `--host` calls)
    #[arg(long, hide = true, conflicts_with = "host")]
    pub emit: bool,
}

impl ApplyArgs {
    /// Applies the diff of the session in `cwd`: 0, or 1 when nothing was applied cleanly.
    pub fn run(
        &self,
        cwd: &Path,
        journal: &Path,
        out: &mut impl Write,
        err: &mut impl Write,
    ) -> i32 {
        match self.apply(cwd, journal, out) {
            Ok(clean) => i32::from(!clean),
            Err(message) => {
                let _ = writeln!(err, "Error: {message}");
                1
            }
        }
    }

    /// Applies the diff of the session of `host`, fetched over `ssh`: 0, or 1 when nothing was applied cleanly.
    pub async fn run_remote(
        &self,
        ssh: &Ssh,
        host: &str,
        cwd: &Path,
        out: &mut impl Write,
        err: &mut impl Write,
    ) -> i32 {
        let result = async {
            let target = Repository::at(cwd).ok_or("not in a git repository")?;
            let script = format!(
                "cd '{}' && {REMOTE_BIN} apply --emit {}",
                target.root.display(),
                self.session.as_deref().unwrap_or("")
            );
            let diff = ssh
                .bytes(host, &["sh", "-c", &format!("'{script}'")])
                .await
                .ok_or_else(|| format!("cannot read the diff of a session on {host}"))?;
            if diff.is_empty() {
                let _ = writeln!(out, "No session of {host} has a diff to apply.");
                return Ok(true);
            }
            target.apply(&format!("of {host}"), &diff, out)
        }
        .await;
        match result {
            Ok(clean) => i32::from(!clean),
            Err(message) => {
                let _ = writeln!(err, "Error: {message}");
                1
            }
        }
    }

    fn apply(&self, cwd: &Path, journal: &Path, out: &mut impl Write) -> Result<bool, String> {
        let target = Repository::at(cwd).ok_or("not in a git repository")?;
        let journal =
            Journal::open(journal).map_err(|error| format!("cannot read the journal: {error}"))?;
        let mut candidates = Vec::new();
        for worktree in target.other_worktrees() {
            let sessions = journal
                .recent_sessions(&worktree.to_string_lossy(), 100)
                .map_err(|error| format!("cannot read the journal: {error}"))?;
            for session in sessions {
                let wanted = self.session.as_deref();
                if wanted.is_none_or(|id| session.id.starts_with(id)) {
                    candidates.push((session.last_message_ms, session.id, worktree.clone()));
                }
            }
        }
        candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
        if candidates.is_empty() {
            return Err(match &self.session {
                Some(id) => format!("no session '{id}' ran in a worktree of this repository"),
                None => "no session ran in a worktree of this repository: a session in direct mode has nothing to apply".into(),
            });
        }
        for (_, id, worktree) in candidates {
            let diff = target.diff_of(&worktree)?;
            if self.emit {
                out.write_all(&diff).map_err(|error| error.to_string())?;
                if !diff.is_empty() {
                    return Ok(true);
                }
                continue;
            }
            if diff.is_empty() {
                if self.session.is_some() {
                    let _ = writeln!(out, "Session {id} changed nothing in its worktree.");
                    return Ok(true);
                }
                continue;
            }
            return target.apply(&id, &diff, out);
        }
        let _ = writeln!(out, "No session has a diff to apply.");
        Ok(true)
    }
}

/// The repository of the directory `tmrw apply` runs in.
struct Repository {
    root: PathBuf,
    common: PathBuf,
}

impl Repository {
    fn at(cwd: &Path) -> Option<Self> {
        let root = PathBuf::from(git(cwd, ["rev-parse", "--show-toplevel"]).ok()?.trim());
        Some(Self {
            common: common_dir(&root)?,
            root,
        })
    }

    /// The worktrees of the repository other than this one.
    fn other_worktrees(&self) -> Vec<PathBuf> {
        let listed = git(&self.root, ["worktree", "list", "--porcelain"]).unwrap_or_default();
        listed
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .map(PathBuf::from)
            .filter(|path| path != &self.root && common_dir(path).as_ref() == Some(&self.common))
            .collect()
    }

    /// Everything `worktree` changed since the commit it was made from, as a binary patch.
    fn diff_of(&self, worktree: &Path) -> Result<Vec<u8>, String> {
        let base = git(worktree, ["merge-base", "HEAD", &self.head()?])?;
        let index = std::env::temp_dir().join(format!("tmrw-apply-{}.index", std::process::id()));
        let mine = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(worktree)
                .env("GIT_INDEX_FILE", &index)
                .args(args)
                .output()
                .map_err(|error| format!("cannot run git: {error}"))?;
            match output.status.success() {
                true => Ok(output.stdout),
                false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
            }
        };
        let diff =
            mine(&["add", "-A"]).and_then(|_| mine(&["diff", "--cached", "--binary", base.trim()]));
        let _ = std::fs::remove_file(&index);
        diff
    }

    fn head(&self) -> Result<String, String> {
        Ok(git(&self.root, ["rev-parse", "HEAD"])?.trim().to_owned())
    }

    /// Replays `diff` here and reports the files it applied and those in conflict.
    fn apply(&self, session: &str, diff: &[u8], out: &mut impl Write) -> Result<bool, String> {
        let mut child = Command::new("git")
            .current_dir(&self.root)
            .args(["apply", "--3way", "--index", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot run git: {error}"))?;
        child
            .stdin
            .take()
            .ok_or("cannot write to git")?
            .write_all(diff)
            .map_err(|error| format!("cannot write to git: {error}"))?;
        let output = child
            .wait_with_output()
            .map_err(|error| format!("cannot run git: {error}"))?;
        let report = String::from_utf8_lossy(&output.stderr);
        let conflicts: Vec<&str> = report
            .lines()
            .filter_map(|line| line.strip_prefix("U "))
            .collect();
        let files = String::from_utf8_lossy(
            &git_bytes(&self.root, ["apply", "--numstat", "-"], diff).unwrap_or_default(),
        )
        .lines()
        .filter_map(|line| line.split('\t').nth(2).map(str::to_owned))
        .collect::<Vec<_>>();
        if !output.status.success() && conflicts.is_empty() {
            return Err(format!(
                "the diff of session {session} does not apply: {}",
                report.trim()
            ));
        }
        let _ = writeln!(
            out,
            "Applied the diff of session {session}: {} file(s).",
            files.len()
        );
        for file in &files {
            let marker = if conflicts.contains(&file.as_str()) {
                "conflict"
            } else {
                "applied"
            };
            let _ = writeln!(out, "  {marker} {file}");
        }
        for line in report.lines().filter(|line| line.contains("onflict")) {
            let _ = writeln!(out, "{line}");
        }
        Ok(output.status.success())
    }
}

fn common_dir(root: &Path) -> Option<PathBuf> {
    let dir = git(root, ["rev-parse", "--git-common-dir"]).ok()?;
    std::fs::canonicalize(root.join(dir.trim())).ok()
}

fn git<I, S>(cwd: &Path, args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    }
}

fn git_bytes<const N: usize>(cwd: &Path, args: [&str; N], input: &[u8]) -> Option<Vec<u8>> {
    let mut child = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(input).ok()?;
    Some(child.wait_with_output().ok()?.stdout)
}
