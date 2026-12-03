//! The working copy of the sessions, read from git for the core ([`Repository`]): the screen
//! shows the worktree and the branch it works in.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use tmrw_core::{Checkout, Repository};

/// The git repository the sessions work in, read with the `git` of the machine.
pub(super) struct GitCheckout {
    cwd: PathBuf,
    /// The worktree the main conversation entered with `EnterWorktree`, if it did.
    entered: Arc<Mutex<Option<PathBuf>>>,
}

impl GitCheckout {
    pub(super) fn new(cwd: PathBuf, entered: Arc<Mutex<Option<PathBuf>>>) -> Self {
        Self { cwd, entered }
    }

    /// Where the working copy stands; `None` out of a repository or without git.
    fn read(cwd: &Path) -> Option<Checkout> {
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("--no-optional-locks")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        };
        let top = git(&["rev-parse", "--show-toplevel"])?;
        let worktree = PathBuf::from(top.trim())
            .file_name()?
            .to_string_lossy()
            .into_owned();
        let status = git(&["status", "--porcelain=v2", "--branch"])?;
        Some(parse(worktree, &status))
    }
}

impl Repository for GitCheckout {
    fn checkout(&self) -> BoxFuture<'static, Option<Checkout>> {
        let cwd = self
            .entered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| self.cwd.clone());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || Self::read(&cwd))
                .await
                .ok()
                .flatten()
        })
    }
}

/// The checkout `git status --porcelain=v2 --branch` describes.
fn parse(worktree: String, status: &str) -> Checkout {
    let mut branch = None;
    let mut ahead = 0;
    let mut changed = 0;
    for line in status.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            branch = (head != "(detached)").then(|| head.to_owned());
        } else if let Some(counts) = line.strip_prefix("# branch.ab +") {
            ahead = counts
                .split_whitespace()
                .next()
                .and_then(|count| count.parse().ok())
                .unwrap_or(0);
        } else if ["1 ", "2 ", "u ", "? "]
            .iter()
            .any(|kind| line.starts_with(kind))
        {
            changed += 1;
        }
    }
    Checkout::new(worktree, branch, ahead, changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_gives_the_branch_what_is_ahead_and_what_changed() {
        let status = "# branch.oid 1234\n# branch.head tui/layout-5\n# branch.upstream \
                      origin/tui/layout-5\n# branch.ab +2 -1\n1 .M N... 100644 100644 100644 a b \
                      src/a.rs\n2 R. N... 100644 100644 100644 a b R100 new.rs\told.rs\n? \
                      notes.md\n! target/\n";

        let checkout = parse("slot-2".into(), status);

        assert_eq!(
            checkout,
            Checkout::new("slot-2".into(), Some("tui/layout-5".into()), 2, 3)
        );
    }

    #[test]
    fn a_detached_head_has_no_branch() {
        let checkout = parse("w".into(), "# branch.oid 1234\n# branch.head (detached)\n");

        assert_eq!(checkout.branch(), None);
        assert_eq!(checkout.changed(), 0);
    }
}
