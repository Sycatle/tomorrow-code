//! `tmrw github install`: the workflow `.github/workflows/tmrw.yml` that runs the composite action
//! of the repository (`action.yml`) on a self-hosted runner labelled `tmrw`, when an issue, a
//! comment or a review holds the trigger phrase.

use std::io::Write;
use std::path::Path;

use clap::{Args, Subcommand};

const WORKFLOW: &str = ".github/workflows/tmrw.yml";
const ACTION: &str = "Sycatle/tomorrow-code@main";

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
}

impl GithubArgs {
    /// Returns the exit code.
    pub fn run(&self, project: &Path, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
        let GithubCommand::Install {
            trigger_phrase,
            force,
        } = &self.command;
        match install(project, trigger_phrase, *force, out) {
            Ok(()) => 0,
            Err(error) => {
                let _ = writeln!(err, "tmrw github install: {error}");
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
