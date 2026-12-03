use std::path::{Path, PathBuf};
use std::time::Duration;

use super::TaskRun;
use super::corpus::{Task, is_test_file};
use super::exec;
use super::harness::{self, Harness};

pub struct Config {
    pub tmrw_bin: String,
    /// The binary of the B version of the prompt; `tmrw_bin` by default.
    pub tmrw_bin_b: String,
    /// Appended to the prompt of the B version (`--append-system-prompt-file`).
    pub prompt_b_file: Option<PathBuf>,
    /// The advisor model of the B version (`--advisor`).
    pub advisor_b: Option<String>,
    pub claude_bin: String,
    pub codex_bin: String,
    pub model: Option<String>,
    pub max_turns: Option<u32>,
    pub timeout: Duration,
    /// Where the local clones of the corpus repositories live.
    pub workspace: PathBuf,
    /// Where the clones made by the bench live.
    pub clones: PathBuf,
}

/// Runs one task with one harness in a throwaway worktree at the task's parent commit: setup,
/// the agent, then the commit's own test files and the oracle. A failure of the bench itself
/// (clone, setup, agent crash or timeout) comes back as `error`, not as a failed oracle.
pub fn run(config: &Config, task: &Task, harness: Harness) -> TaskRun {
    let mut run = TaskRun {
        task: task.id.clone(),
        harness,
        passed: false,
        duration_ms: 0,
        metrics: None,
        error: None,
        cached: false,
    };
    if let Err(error) = execute(config, task, harness, &mut run) {
        run.error = Some(error);
    }
    run
}

fn execute(
    config: &Config,
    task: &Task,
    harness: Harness,
    run: &mut TaskRun,
) -> Result<(), String> {
    let worktree = Worktree::create(config, task)?;
    let dir = worktree.path();

    if !task.setup.is_empty() {
        let setup = exec::run(exec::bash(&task.setup), &dir, None, config.timeout)?;
        if !setup.success {
            return Err(format!(
                "setup failed: {}",
                tail(&setup.stderr, &setup.stdout)
            ));
        }
    }

    let bin = match harness {
        Harness::Tmrw => &config.tmrw_bin,
        Harness::TmrwB => &config.tmrw_bin_b,
        Harness::Claude => &config.claude_bin,
        Harness::Codex => &config.codex_bin,
    };
    let mut command = match harness {
        Harness::Codex => harness::codex_command(bin, config.model.as_deref()),
        _ => harness::command(bin, config.model.as_deref(), config.max_turns),
    };
    if let (Harness::TmrwB, Some(file)) = (harness, &config.prompt_b_file) {
        command.arg("--append-system-prompt-file").arg(file);
    }
    if let (Harness::TmrwB, Some(model)) = (harness, &config.advisor_b) {
        command.arg("--advisor").arg(model);
    }
    let agent = exec::run(
        command,
        &dir,
        Some(&harness::prompt(&task.statement)),
        config.timeout,
    )?;
    run.duration_ms = agent.wall.as_millis() as u64;
    run.metrics = harness.read(&agent.stdout, config.model.as_deref());
    if agent.timed_out {
        run.error = Some(format!(
            "agent timed out after {}s",
            config.timeout.as_secs()
        ));
    } else if run.metrics.is_none() {
        run.error = Some(format!(
            "no result from the agent: {}",
            tail(&agent.stderr, &agent.stdout)
        ));
    }

    apply_reference_tests(&dir, task)?;
    let oracle = exec::run(exec::bash(&task.oracle), &dir, None, config.timeout)?;
    let output = format!("{}{}", oracle.stdout, oracle.stderr);
    run.passed = oracle.success && task.tests.iter().all(|name| output.contains(name.as_str()));
    Ok(())
}

/// Copies the test files of the reference commit over the agent's tree, so the oracle judges
/// the agent's code against the commit's tests whatever the agent did to the tests.
fn apply_reference_tests(dir: &Path, task: &Task) -> Result<(), String> {
    let diff = exec::run(
        exec::git(&[
            "diff",
            "--name-status",
            "--no-renames",
            &task.parent,
            &task.reference,
        ]),
        dir,
        None,
        Duration::from_secs(120),
    )?;
    if !diff.success {
        return Err(format!("git diff failed: {}", tail(&diff.stderr, "")));
    }
    for line in diff.stdout.lines() {
        let Some((status, path)) = line.split_once('\t') else {
            continue;
        };
        if !is_test_file(&task.language, path) {
            continue;
        }
        if status == "D" {
            let _ = std::fs::remove_file(dir.join(path));
            continue;
        }
        let checkout = exec::run(
            exec::git(&["checkout", "-q", &task.reference, "--", path]),
            dir,
            None,
            Duration::from_secs(120),
        )?;
        if !checkout.success {
            return Err(format!(
                "cannot restore {path}: {}",
                tail(&checkout.stderr, "")
            ));
        }
    }
    Ok(())
}

/// A detached worktree of the task's parent commit, removed on drop.
struct Worktree {
    source: PathBuf,
    root: tempfile::TempDir,
}

impl Worktree {
    fn create(config: &Config, task: &Task) -> Result<Self, String> {
        let source = source_repo(config, task)?;
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let worktree = Self { source, root };
        let add = exec::run(
            exec::git(&[
                "worktree",
                "add",
                "-q",
                "--detach",
                &worktree.path_str(),
                &task.parent,
            ]),
            &worktree.source,
            None,
            Duration::from_secs(300),
        )?;
        if !add.success {
            return Err(format!(
                "git worktree add failed: {}",
                tail(&add.stderr, "")
            ));
        }
        Ok(worktree)
    }

    fn path(&self) -> PathBuf {
        self.root.path().join("wt")
    }

    fn path_str(&self) -> String {
        self.path().to_string_lossy().into_owned()
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let _ = exec::run(
            exec::git(&["worktree", "remove", "--force", &self.path_str()]),
            &self.source,
            None,
            Duration::from_secs(120),
        );
        let _ = exec::run(
            exec::git(&["worktree", "prune"]),
            &self.source,
            None,
            Duration::from_secs(120),
        );
    }
}

/// A clone that holds the reference commit: the user's own clone when there is one, else the
/// bench's clone, made or fetched on demand.
fn source_repo(config: &Config, task: &Task) -> Result<PathBuf, String> {
    let name = repo_name(&task.repo);
    // The local clone of `private-repo` is named `sycode-v1`.
    let local = [
        name,
        if name == "private-repo" {
            "sycode-v1"
        } else {
            name
        },
    ]
    .iter()
    .map(|dir| config.workspace.join(dir))
    .find(|dir| dir.join(".git").exists() && has_commit(dir, task) && origin(dir) == task.repo);
    if let Some(local) = local {
        return Ok(local);
    }
    let clone = config.clones.join(name);
    if !clone.join(".git").exists() {
        std::fs::create_dir_all(&config.clones).map_err(|error| error.to_string())?;
        let cloned = exec::run(
            exec::git(&[
                "clone",
                "-q",
                "--no-checkout",
                &task.repo,
                &clone.to_string_lossy(),
            ]),
            &config.clones,
            None,
            Duration::from_secs(1800),
        )?;
        if !cloned.success {
            return Err(format!("git clone failed: {}", tail(&cloned.stderr, "")));
        }
    }
    if !has_commit(&clone, task) {
        exec::run(
            exec::git(&["fetch", "-q", "origin"]),
            &clone,
            None,
            Duration::from_secs(1800),
        )?;
    }
    if !has_commit(&clone, task) {
        return Err(format!("commit {} is not in {}", task.reference, task.repo));
    }
    Ok(clone)
}

fn repo_name(repo: &str) -> &str {
    let repo = repo.trim_end_matches('/').trim_end_matches(".git");
    repo.rsplit(['/', ':']).next().unwrap_or(repo)
}

fn has_commit(dir: &Path, task: &Task) -> bool {
    [&task.parent, &task.reference].iter().all(|sha| {
        std::process::Command::new("git")
            .args(["cat-file", "-e", &format!("{sha}^{{commit}}")])
            .current_dir(dir)
            .output()
            .is_ok_and(|output| output.status.success())
    })
}

fn origin(dir: &Path) -> String {
    std::process::Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(dir)
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// The last lines of `primary`, or of `fallback` when it is empty.
fn tail(primary: &str, fallback: &str) -> String {
    let text = if primary.trim().is_empty() {
        fallback
    } else {
        primary
    };
    let lines = text.trim().lines().collect::<Vec<_>>();
    lines[lines.len().saturating_sub(5)..].join(" | ")
}
