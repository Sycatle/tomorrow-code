//! `/batch`: the units of an approved plan become nodes of the task graph, each in a worktree of
//! its own (a warm one when the pool has one) and each ending in its own pull request. The
//! executor starts them as the admission control lets them in, a fresh session per unit.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use clap::Args;
use serde::Deserialize;
use serde_json::{Value, json};
use tmrw_store::{NewNode, NodeKind, TaskGraph};
use tmrw_worktree::{Request, WorktreeSettings, Worktrees, repository};

use super::DaemonPaths;
use super::protocol::{INVALID_REQUEST, REFUSED, RpcError};

/// Claude Code's `/batch` takes between five and thirty units.
const UNITS: std::ops::RangeInclusive<usize> = 5..=30;

/// What a unit is told, after its own instructions.
const CLOSING: &str = "\n\nWhen the work is done: run the project's checks and fix what they show, \
commit, push the branch and open a pull request with `gh pr create` (a short title, a body that \
says what changed and the checks that passed). Work only on this unit; the other units run in \
their own worktrees.";

#[derive(Debug, Args)]
pub struct BatchArgs {
    /// The ticket every unit is linked to, so that its budget applies
    #[arg(long)]
    pub ticket: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Unit {
    title: String,
    prompt: String,
}

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(INVALID_REQUEST, message)
}

/// Files the units of `params` (`root`, `units`, `ticket`) and tells where each one runs.
pub(super) async fn start(journal: Option<&Path>, params: &Value) -> Result<Value, RpcError> {
    let journal = journal.ok_or_else(|| RpcError::new(REFUSED, "the daemon has no journal"))?;
    let units: Vec<Unit> = serde_json::from_value(params["units"].clone())
        .map_err(|error| invalid(error.to_string()))?;
    if !UNITS.contains(&units.len()) {
        return Err(invalid(format!(
            "a batch has between {} and {} units, not {}",
            UNITS.start(),
            UNITS.end(),
            units.len()
        )));
    }
    let root = PathBuf::from(params["root"].as_str().unwrap_or_default());
    let ticket = params["ticket"].as_str().map(str::to_owned);
    let (repository, _) = repository(&root)
        .await
        .ok_or_else(|| RpcError::new(REFUSED, "not in a git repository"))?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let service = Worktrees::new(
        tmrw_hooks::Hooks::default(),
        WorktreeSettings::load(&repository, home.as_deref()),
    );
    let mut graph =
        TaskGraph::open(journal).map_err(|error| RpcError::new(REFUSED, error.to_string()))?;
    let batch = crate::session::uuid();
    let mut filed = Vec::new();
    for (index, unit) in units.iter().enumerate() {
        let name = format!("batch-{}-{}", &batch[..8], index + 1);
        let branch = format!("batch/{}-{}", &batch[..8], index + 1);
        let made = service
            .create(Request {
                owner: &name,
                session: &name,
                launch: &repository,
                name: &name,
                branch: &branch,
                what: "worktree",
                pooled: true,
            })
            .await
            .map_err(|error| RpcError::new(REFUSED, error))?;
        let node = graph
            .add(NewNode {
                kind: NodeKind::Pr,
                title: format!("{}\n\n{}{CLOSING}", unit.title, unit.prompt),
                ticket: ticket.clone(),
                depends_on: Vec::new(),
                worktree: Some(made.path.display().to_string()),
                branch: made.branch.clone().or(Some(branch)),
            })
            .map_err(|error| RpcError::new(REFUSED, error.to_string()))?;
        filed.push(json!({
            "node": node.0,
            "title": unit.title,
            "worktree": made.path,
            "branch": made.branch,
        }));
    }
    Ok(json!({ "batch": batch, "units": filed }))
}

/// Reads the units on stdin and files them with the daemon.
pub async fn run(
    paths: &DaemonPaths,
    args: BatchArgs,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let mut text = String::new();
    if let Err(error) = std::io::stdin().read_to_string(&mut text) {
        let _ = writeln!(err, "cannot read the units: {error}");
        return 1;
    }
    let units: Value = match serde_json::from_str(&text) {
        Ok(units) => units,
        Err(error) => {
            let _ = writeln!(err, "the units are not JSON: {error}");
            return 1;
        }
    };
    let params = json!({
        "root": std::env::current_dir().unwrap_or_default(),
        "units": units,
        "ticket": args.ticket,
    });
    match super::sessions::call(paths, super::protocol::BATCH_START, params).await {
        Ok(result) => {
            for unit in result["units"].as_array().into_iter().flatten() {
                let _ = writeln!(
                    out,
                    "unit {} {} in {}",
                    unit["node"],
                    unit["title"].as_str().unwrap_or_default(),
                    unit["worktree"].as_str().unwrap_or_default()
                );
            }
            0
        }
        Err(message) => {
            let _ = writeln!(err, "{message}");
            1
        }
    }
}
