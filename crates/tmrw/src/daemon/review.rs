//! The end of a PR node: the guard (the proof commands of its criteria), the cold reviewer on the
//! diff since the base, and the merge of a green PR. What the executor files in the graph stays
//! with `autonomy`; this holds what runs a command or reads a verdict.

use std::path::{Path, PathBuf};
use std::process::Command;

use tmrw_context::AgentRole;
use tmrw_store::{Criterion, MissionLedger};

/// Where the diff of a PR starts.
pub(super) const BASE: &str = "origin/main";
/// How many executors a PR gets before it fails.
pub(super) const ATTEMPTS: u32 = 3;
/// The title of a review node starts with this, then the id of the PR node it judges.
const REVIEW_OF: &str = "review of node ";
/// Files whose change is a new dependency: a person decides before the merge.
const LOCKS: [&str; 7] = [
    "Cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lockb",
    "uv.lock",
    "go.sum",
];

/// What a reviewer concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    Ok,
    Block,
}

impl Verdict {
    /// The last `VERDICT:` line of `text`; a text without one blocks.
    pub(super) fn of(text: &str) -> Self {
        let last = text
            .lines()
            .rev()
            .find_map(|line| line.trim().strip_prefix("VERDICT:"));
        match last.map(|rest| rest.trim().to_ascii_lowercase()) {
            Some(word) if word == "ok" => Self::Ok,
            _ => Self::Block,
        }
    }
}

/// The review node title that judges the PR node `node`, with `scope` under it.
pub(super) fn review_title(node: i64, scope: &str) -> String {
    format!("{REVIEW_OF}{node}\n\n{scope}")
}

/// The PR node a review node title names.
pub(super) fn reviewed(title: &str) -> Option<i64> {
    title
        .lines()
        .next()?
        .strip_prefix(REVIEW_OF)?
        .trim()
        .parse()
        .ok()
}

/// The task of a reviewer session on the PR scoped by `scope`.
pub(super) fn reviewer_prompt(scope: &str, criteria: &[Criterion]) -> String {
    let judged: String = criteria
        .iter()
        .filter(|criterion| criterion.proof_command.is_none())
        .map(|criterion| format!("- {}: {}\n", criterion.id, criterion.text))
        .collect();
    format!(
        "{}Review the diff of this worktree since `{BASE}` (`git diff {BASE}...HEAD`).\n\n## Scope\n{scope}\n\n## Criteria you judge\n{}",
        AgentRole::reviewer().render(),
        if judged.is_empty() { "none\n" } else { &judged }
    )
}

/// The proof commands of the criteria of `mission`, run in `worktree`; each outcome is recorded.
/// Returns the criteria whose command failed.
pub(super) fn run_proofs(
    ledger: &MissionLedger,
    mission: &str,
    worktree: &Path,
) -> Result<Vec<Criterion>, tmrw_store::Error> {
    let mut failed = Vec::new();
    for criterion in ledger.criteria(mission)? {
        let Some(command) = &criterion.proof_command else {
            continue;
        };
        let passes = Command::new("sh")
            .arg("-c")
            .arg(command)
            .current_dir(worktree)
            .output()
            .is_ok_and(|output| output.status.success());
        ledger.record_proof(mission, &criterion.id, passes)?;
        ledger.engine_fact(
            mission,
            &format!(
                "proof `{command}` of {} {}",
                criterion.id,
                if passes { "passes" } else { "fails" }
            ),
        )?;
        if !passes {
            failed.push(criterion);
        }
    }
    Ok(failed)
}

fn git(worktree: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The commit the change of `worktree` starts from: its merge-base with the target branch.
pub(super) fn merge_base(worktree: &Path) -> Option<String> {
    git(worktree, &["merge-base", BASE, "HEAD"]).map(|out| out.trim().to_owned())
}

/// The first of `commands` that exits non-zero in `worktree`, run by the shell in order.
pub(super) fn first_failing(commands: &[String], worktree: &Path) -> Option<String> {
    commands
        .iter()
        .find(|command| {
            !Command::new("sh")
                .arg("-c")
                .arg(command)
                .current_dir(worktree)
                .output()
                .is_ok_and(|output| output.status.success())
        })
        .cloned()
}

/// Whether the diff of `worktree` since the base changes a lock file: a new dependency.
pub(super) fn adds_dependency(worktree: &Path) -> bool {
    let range = format!("{BASE}...HEAD");
    git(worktree, &["diff", "--name-only", &range]).is_some_and(|names| {
        names
            .lines()
            .any(|name| LOCKS.iter().any(|lock| name.ends_with(lock)))
    })
}

/// Why the merge of the green PR of `worktree` goes to a person, `None` when it merges by itself.
/// A new dependency always does; the boundary commands of a plugin only with `safe`.
pub(super) fn merge_hold(
    worktree: &Path,
    mechanics: &tmrw_core::Mechanics,
    fast: bool,
) -> Option<&'static str> {
    if adds_dependency(worktree) {
        return Some("adds a dependency");
    }
    let base = merge_base(worktree).unwrap_or_else(|| BASE.to_owned());
    if !fast && first_failing(&mechanics.boundary(&base), worktree).is_some() {
        return Some("crosses the boundary of the plugin");
    }
    mechanics
        .decides(size(worktree))
        .then_some("is of a size the plugin leaves to a person")
}

/// The size of the change since the base, by changed lines: `S` up to 50, `M` up to 300, else `L`.
pub(super) fn size(worktree: &Path) -> &'static str {
    let range = format!("{BASE}...HEAD");
    let lines: u64 = git(worktree, &["diff", "--numstat", &range])
        .unwrap_or_default()
        .lines()
        .flat_map(|line| line.split('\t').take(2))
        .filter_map(|count| count.parse::<u64>().ok())
        .sum();
    match lines {
        0..=50 => "S",
        51..=300 => "M",
        _ => "L",
    }
}

/// Merges the pull request of the branch of `worktree`, squashed.
///
/// # Errors
/// What `gh` said.
pub(super) fn merge(worktree: &Path) -> Result<(), String> {
    publish(worktree, "gh")?;
    let output = Command::new("gh")
        .args(["pr", "merge", "--squash", "--delete-branch"])
        .current_dir(worktree)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// The failed attempts of a PR node, kept next to the journal: the executor moves to the strong
/// model after two, and the PR runs out of attempts after [`ATTEMPTS`].
pub(super) struct Failures {
    file: PathBuf,
}

impl Failures {
    pub(super) fn of(journal: &Path, node: i64) -> Self {
        Self {
            file: side_file(journal, "failures", node),
        }
    }

    /// The failed attempts, and the most criteria met at the end of an attempt.
    fn read(&self) -> (u32, usize) {
        let text = std::fs::read_to_string(&self.file).unwrap_or_default();
        let mut numbers = text.split_whitespace();
        let count = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        let met = numbers.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        (count, met)
    }

    /// How many attempts of the PR failed.
    pub(super) fn count(&self) -> u32 {
        self.read().0
    }

    /// Settles an attempt that ended unfinished with `met` criteria met: it failed only when it
    /// met no new criterion, since an executor meets one criterion per session. Returns the
    /// failed attempts.
    pub(super) fn settle(&self, met: usize) -> u32 {
        let (count, best) = self.read();
        let count = if met > best { count } else { count + 1 };
        let _ = std::fs::write(&self.file, format!("{count} {}", met.max(best)));
        count
    }
}

/// Pushes the branch of `worktree` and opens its pull request with `gh` when it has none, so
/// that the merge finds one: the executor only commits.
pub(super) fn publish(worktree: &Path, gh: &str) -> Result<(), String> {
    git(worktree, &["push", "--quiet", "-u", "origin", "HEAD"])
        .ok_or("the branch did not push to origin")?;
    let has_one = Command::new(gh)
        .args(["pr", "view"])
        .current_dir(worktree)
        .output()
        .is_ok_and(|output| output.status.success());
    if has_one {
        return Ok(());
    }
    let output = Command::new(gh)
        .args(["pr", "create", "--fill"])
        .current_dir(worktree)
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// Brings the project checkout up to its remote after a merge, so the pilot reads the box the
/// merged PR checked: only a clean checkout on the default branch, and only by fast-forward.
pub(super) fn fast_forward(checkout: &Path) -> Result<(), String> {
    let branch = git(checkout, &["symbolic-ref", "--short", "HEAD"])
        .map(|out| out.trim().to_owned())
        .ok_or("the checkout is not on a branch")?;
    let default = git(
        checkout,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .and_then(|out| out.trim().strip_prefix("origin/").map(str::to_owned))
    .unwrap_or_else(|| "main".to_owned());
    if branch != default {
        return Err(format!("the checkout is on {branch}, not {default}"));
    }
    if git(checkout, &["status", "--porcelain", "--untracked-files=no"])
        .is_none_or(|out| !out.trim().is_empty())
    {
        return Err("the checkout has uncommitted changes".to_owned());
    }
    git(
        checkout,
        &["pull", "--ff-only", "--quiet", "origin", &default],
    )
    .map(|_| ())
    .ok_or_else(|| format!("{default} does not fast-forward to origin/{default}"))
}

/// The file next to the journal where a node keeps `what`, as text.
pub(super) fn side_file(journal: &Path, what: &str, node: i64) -> PathBuf {
    journal.with_file_name(format!("{what}-{node}.txt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&status.stderr)
        );
    }

    #[test]
    fn publishing_pushes_the_branch_and_needs_a_pull_request() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        run(dir.path(), &["init", "--bare", "-b", "main", "origin"]);
        run(dir.path(), &["clone", "-q", "origin", "work"]);
        run(&work, &["checkout", "-q", "-b", "pr/7"]);
        run(&work, &["commit", "-q", "--allow-empty", "-m", "change"]);

        // `true` stands for a `gh` that finds the pull request of the branch.
        publish(&work, "true").unwrap();
        let origin = dir.path().join("origin");
        assert!(git(&origin, &["rev-parse", "--verify", "pr/7"]).is_some());
        // `false` stands for a `gh` that finds none and cannot open one.
        assert!(publish(&work, "false").is_err());
    }

    #[test]
    fn a_clean_checkout_on_the_default_branch_fast_forwards_and_a_dirty_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let (checkout, other) = (dir.path().join("checkout"), dir.path().join("other"));
        run(dir.path(), &["init", "--bare", "-b", "main", "origin"]);
        run(dir.path(), &["clone", "-q", "origin", "other"]);
        run(&other, &["commit", "-q", "--allow-empty", "-m", "one"]);
        run(&other, &["push", "-q", "origin", "HEAD:main"]);
        run(dir.path(), &["clone", "-q", "origin", "checkout"]);
        run(&other, &["commit", "-q", "--allow-empty", "-m", "two"]);
        run(&other, &["push", "-q", "origin", "HEAD:main"]);
        let head = |repo: &Path| git(repo, &["rev-parse", "HEAD"]).unwrap();

        fast_forward(&checkout).unwrap();
        assert_eq!(head(&checkout), head(&other));

        run(&other, &["commit", "-q", "--allow-empty", "-m", "three"]);
        run(&other, &["push", "-q", "origin", "HEAD:main"]);
        std::fs::write(checkout.join("f"), "x").unwrap();
        run(&checkout, &["add", "f"]);
        assert!(fast_forward(&checkout).is_err());
        assert_ne!(head(&checkout), head(&other));
    }

    #[test]
    fn the_last_verdict_line_decides_and_none_blocks() {
        assert_eq!(Verdict::of("fine\nVERDICT: ok\n"), Verdict::Ok);
        assert_eq!(
            Verdict::of("VERDICT: ok\nbut\nVERDICT: block"),
            Verdict::Block
        );
        assert_eq!(Verdict::of("no line"), Verdict::Block);
        assert_eq!(reviewed(&review_title(7, "x")), Some(7));
    }

    #[test]
    fn an_attempt_fails_only_when_it_meets_no_new_criterion() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal.db");
        let failures = Failures::of(&journal, 4);
        assert_eq!(failures.count(), 0);
        for met in 1..=5 {
            assert_eq!(failures.settle(met), 0, "a new criterion met is progress");
        }
        assert_eq!(failures.settle(5), 1);
        assert_eq!(failures.settle(4), 2);
        assert_eq!(Failures::of(&journal, 4).count(), 2);
        assert_eq!(Failures::of(&journal, 5).count(), 0);
    }

    #[test]
    fn a_new_dependency_goes_to_a_person_in_every_profile() {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let status = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "git {args:?}");
        };
        run(&["init", "-q"]);
        std::fs::write(dir.path().join("Cargo.toml"), "[package]\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "base"]);
        run(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        let mechanics = tmrw_core::Mechanics::default();
        std::fs::write(dir.path().join("src.rs"), "fn main() {}\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "code"]);
        assert_eq!(merge_hold(dir.path(), &mechanics, true), None);
        std::fs::write(dir.path().join("Cargo.lock"), "version = 4\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-qm", "dependency"]);
        for fast in [true, false] {
            assert_eq!(
                merge_hold(dir.path(), &mechanics, fast),
                Some("adds a dependency")
            );
        }
    }
}
