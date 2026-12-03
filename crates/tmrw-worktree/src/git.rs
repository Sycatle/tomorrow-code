use std::path::{Path, PathBuf};

/// Runs git in `dir`; its stdout, trimmed, or its stderr as the error.
///
/// # Errors
/// What git wrote on stderr, or why it did not run.
pub async fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("cannot run git: {error}"))?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned()),
        false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    }
}

/// The root of the main checkout of the repository that holds `dir`, and its git directory, both
/// free of symbolic links; `None` out of a repository with a working tree.
pub async fn repository(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let common = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    .ok()?;
    let git_dir = std::fs::canonicalize(common).ok()?;
    let root = git_dir
        .parent()
        .filter(|_| git_dir.file_name().is_some_and(|name| name == ".git"))?
        .to_path_buf();
    Some((root, git_dir))
}
