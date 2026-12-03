//! The git worktree a background session worked in, removed with its card when that loses
//! nothing the person did not agree to lose.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The worktree to remove, if `cwd` is a linked one and removing it is safe.
///
/// # Errors
/// What would be lost, and the option that agrees to it.
pub fn check(cwd: &Path, discard_unpushed: bool, force: bool) -> Result<Option<PathBuf>, String> {
    if !cwd.join(".git").is_file() {
        return Ok(None);
    }
    if !force && git(cwd, &["status", "--porcelain"]).is_none_or(|status| !status.is_empty()) {
        return Err(format!(
            "the worktree {} has changes that are not committed. Use --force-remove-worktree to remove it anyway.",
            cwd.display()
        ));
    }
    if !discard_unpushed
        && git(
            cwd,
            &["log", "--branches", "--not", "--remotes", "--oneline"],
        )
        .is_none_or(|log| !log.is_empty())
    {
        return Err(format!(
            "the worktree {} has commits that are not pushed. Use --discard-unpushed to remove it anyway.",
            cwd.display()
        ));
    }
    Ok(Some(cwd.to_owned()))
}

/// Removes a worktree `check` accepted.
pub fn remove(worktree: &Path) -> Result<(), String> {
    let common = git(
        worktree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok_or_else(|| "cannot find the repository of the worktree".to_owned())?;
    let output = Command::new("git")
        .arg(format!("--git-dir={common}"))
        .args(["worktree", "remove", "--force"])
        .arg(worktree)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}
