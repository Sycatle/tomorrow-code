//! `tmrw github install`: the workflow `.github/workflows/tmrw.yml` that runs the composite action
//! of the repository (`action.yml`) on a self-hosted runner labelled `tmrw`, when an issue, a
//! comment or a review holds the trigger phrase.

use std::io::Write;
use std::path::Path;
use std::process::{Command as Process, Stdio};

use clap::{Args, Subcommand};

const WORKFLOW: &str = ".github/workflows/tmrw.yml";
const ACTION: &str = "tomorrow-dev/tomorrow-code@main";

#[derive(Debug, Args)]
pub struct GithubArgs {
    #[command(subcommand)]
    command: GithubCommand,
}

#[derive(Debug, Subcommand)]
enum GithubCommand {
    /// Write the workflow that answers `@tmrw` on issues and pull requests
    Install {
        /// The phrase that calls tmrw
        #[arg(long, default_value = "@tmrw")]
        trigger_phrase: String,
        /// Replace a workflow that already exists
        #[arg(long)]
        force: bool,
    },
    /// Answer the event of the workflow run (`GITHUB_EVENT_PATH`) with a comment
    Run {
        /// A prompt that replaces the text of the event
        #[arg(long)]
        prompt: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct PrArgs {
    /// Number of the pull request to check out
    number: u64,
}

impl PrArgs {
    /// Checks the branch out with `gh`, then opens tmrw on it, on the session linked to the pull
    /// request when there is one. Returns the exit code.
    pub fn run(&self, journal: &Path, err: &mut dyn Write) -> i32 {
        let number = self.number.to_string();
        let branch = format!("pr/{number}");
        let checkout = Process::new("gh")
            .args(["pr", "checkout", &number, "--branch", &branch, "--force"])
            .status();
        if !checkout.is_ok_and(|status| status.success()) {
            let _ = writeln!(
                err,
                "tmrw pr: cannot check out PR #{number}, is gh installed and logged in?"
            );
            return 1;
        }
        let linked = tmrw_store::Journal::open(journal)
            .ok()
            .and_then(|journal| journal.session_for_pr(&number).ok().flatten())
            .is_some();
        let mut command = match std::env::current_exe() {
            Ok(exe) => Process::new(exe),
            Err(error) => {
                let _ = writeln!(err, "tmrw pr: {error}");
                return 1;
            }
        };
        if linked {
            command.args(["--from-pr", &number]);
        }
        match command.status() {
            Ok(status) => status.code().unwrap_or(1),
            Err(error) => {
                let _ = writeln!(err, "tmrw pr: {error}");
                1
            }
        }
    }
}

impl GithubArgs {
    /// Returns the exit code.
    pub fn run(&self, project: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        let result = match &self.command {
            GithubCommand::Install {
                trigger_phrase,
                force,
            } => install(project, trigger_phrase, *force, out),
            GithubCommand::Run { prompt } => run_event(prompt.as_deref(), out),
        };
        match result {
            Ok(()) => 0,
            Err(error) => {
                let _ = writeln!(err, "tmrw github: {error}");
                1
            }
        }
    }
}

/// The workflow text for a trigger phrase.
pub fn workflow(trigger_phrase: &str) -> String {
    let phrase = trigger_phrase.replace('\'', "''");
    format!(
        "name: tmrw\n\
on:\n  issue_comment:\n    types: [created]\n  issues:\n    types: [opened, assigned]\n  pull_request_review_comment:\n    types: [created]\n  pull_request_review:\n    types: [submitted]\n\
jobs:\n  tmrw:\n    runs-on: [self-hosted, tmrw]\n    permissions:\n      contents: write\n      issues: write\n      pull-requests: write\n    steps:\n      - uses: actions/checkout@v4\n      - uses: {ACTION}\n        with:\n          trigger_phrase: '{phrase}'\n"
    )
}

fn install(
    project: &Path,
    trigger_phrase: &str,
    force: bool,
    out: &mut dyn Write,
) -> std::io::Result<()> {
    let path = project.join(WORKFLOW);
    if path.exists() && !force {
        return Err(std::io::Error::other(format!(
            "{WORKFLOW} exists, --force replaces it"
        )));
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, workflow(trigger_phrase))?;
    writeln!(out, "Wrote {WORKFLOW}.")?;
    writeln!(
        out,
        "Runner: on the host of the daemon, with tmrw logged in, register one labelled `tmrw`:\n  \
         gh api -X POST repos/{{owner}}/{{repo}}/actions/runners/registration-token --jq .token\n  \
         ./config.sh --url https://github.com/{{owner}}/{{repo}} --token <token> --labels tmrw"
    )
}

/// The prompt of an issue, pull request, comment or review event.
fn event_prompt(event: &serde_json::Value, repo: &str, actor: &str) -> String {
    let text = |pointer: &str| {
        event
            .pointer(pointer)
            .and_then(|v| v.as_str())
            .unwrap_or("")
    };
    let target =
        if event.get("pull_request").is_some() || event["issue"].get("pull_request").is_some() {
            "pull request"
        } else {
            "issue"
        };
    let (title, body) = if event.get("pull_request").is_some() {
        (text("/pull_request/title"), text("/pull_request/body"))
    } else {
        (text("/issue/title"), text("/issue/body"))
    };
    let request = [text("/comment/body"), text("/review/body")]
        .into_iter()
        .find(|t| !t.is_empty())
        .unwrap_or(body);
    format!("Repository {repo}, {target}: {title}\n\n{body}\n\nRequest from {actor}:\n{request}")
}

fn run_event(prompt: Option<&str>, out: &mut dyn Write) -> std::io::Result<()> {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let path = std::env::var("GITHUB_EVENT_PATH")
        .map_err(|_| std::io::Error::other("GITHUB_EVENT_PATH is not set"))?;
    let event: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)
        .map_err(|error| std::io::Error::other(format!("event: {error}")))?;
    let (repo, actor) = (var("GITHUB_REPOSITORY"), var("GITHUB_ACTOR"));
    let prompt = prompt
        .map(str::to_owned)
        .unwrap_or_else(|| event_prompt(&event, &repo, &actor));
    let reply = Process::new(std::env::current_exe()?)
        .arg("-p")
        .arg(&prompt)
        .stderr(Stdio::inherit())
        .output()?;
    if !reply.status.success() {
        return Err(std::io::Error::other("tmrw -p failed"));
    }
    let reply = String::from_utf8_lossy(&reply.stdout).into_owned();
    let number = event
        .pointer("/issue/number")
        .or_else(|| event.pointer("/pull_request/number"))
        .and_then(serde_json::Value::as_u64);
    let Some(number) = number else {
        return writeln!(out, "{reply}");
    };
    let mut gh = Process::new("gh")
        .args([
            "issue",
            "comment",
            &number.to_string(),
            "--repo",
            &repo,
            "--body-file",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = gh.stdin.take() {
        stdin.write_all(reply.as_bytes())?;
    }
    if gh.wait()?.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("gh issue comment failed"))
    }
}
