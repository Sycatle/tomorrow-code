//! When a backlog ticket was delivered (decision D4): the date of the commit that checked its
//! box, read by `git log -p` on the file, incrementally from the last commit read.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Error;

use super::identity::normalize;

/// The dates the history of one file gives, kept between readings.
#[derive(Debug, Clone, Default)]
pub struct DeliveryDates {
    /// The last commit read; the next reading starts after it.
    read_up_to: Option<String>,
    /// The first line of a checked item, normalized, and when it was first committed checked, in
    /// milliseconds since the epoch.
    checked: HashMap<String, i64>,
}

impl DeliveryDates {
    /// The date a checked item whose first line normalizes to `first_line` was committed with
    /// its box checked; `None` when it was not (no git, a change not committed yet): the caller
    /// then falls back on the date it observed the delivery.
    pub fn of(&self, first_line: &str) -> Option<i64> {
        self.checked.get(first_line).copied()
    }

    /// Reads the commits of `file` made since the last reading. A folder without git, or a file
    /// git does not know, gives no date and no error.
    pub fn refresh(&mut self, file: &Path) -> Result<(), Error> {
        let Some((root, relative)) = repository_of(file) else {
            return Ok(());
        };
        let Some(head) = git(&root, &["rev-parse", "--verify", "-q", "HEAD"])? else {
            return Ok(());
        };
        let head = head.trim().to_owned();
        if self.read_up_to.as_deref() == Some(head.as_str()) {
            return Ok(());
        }
        let range = match &self.read_up_to {
            Some(last) => format!("{last}..{head}"),
            None => head.clone(),
        };
        let relative = relative.to_string_lossy();
        let log = git(
            &root,
            &[
                "log",
                "--reverse",
                "--no-color",
                "--no-ext-diff",
                "--format=%x01%ct",
                "-p",
                "-U0",
                &range,
                "--",
                &relative,
            ],
        )?
        .unwrap_or_default();
        let mut at_ms = None;
        for line in log.lines() {
            if let Some(secs) = line.strip_prefix('\u{1}') {
                at_ms = secs.trim().parse::<i64>().ok().map(|secs| secs * 1000);
                continue;
            }
            let Some(added) = line.strip_prefix('+').filter(|_| !line.starts_with("+++")) else {
                continue;
            };
            let Some(text) = checked_text(added.trim_start()) else {
                continue;
            };
            if let Some(at) = at_ms {
                self.checked.entry(normalize(text)).or_insert(at);
            }
        }
        self.read_up_to = Some(head);
        Ok(())
    }
}

/// The text of a checked item.
fn checked_text(line: &str) -> Option<&str> {
    let rest = ["- ", "* ", "+ "]
        .iter()
        .find_map(|bullet| line.strip_prefix(bullet))?;
    rest.strip_prefix("[x]")
        .or_else(|| rest.strip_prefix("[X]"))
}

/// The work tree `file` is in, and its path inside it.
fn repository_of(file: &Path) -> Option<(PathBuf, PathBuf)> {
    let file = std::fs::canonicalize(file).ok()?;
    let root = file
        .ancestors()
        .skip(1)
        .find(|dir| dir.join(".git").exists())?
        .to_path_buf();
    let relative = file.strip_prefix(&root).ok()?.to_path_buf();
    Some((root, relative))
}

/// The output of `git` in `root`, or `None` when it fails (no commit yet, an unknown file).
fn git(root: &Path, args: &[&str]) -> Result<Option<String>, Error> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|error| Error::Git(error.to_string()))?;
    Ok(output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
}
