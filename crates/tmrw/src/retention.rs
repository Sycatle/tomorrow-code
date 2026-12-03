//! `tmrw db`, `tmrw purge` and the pass of retention at startup (ADR 0003, amended 2026-12-03).
//! The deleting is the journal writer's (`tmrw-store`); this file reads the period, asks for the
//! pass, and clears what lives beside the journal for the sessions that are gone.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};
use serde_json::{Value, json};
use tmrw_config::{Dirs, Origin, RetentionPeriod, Schema, SettingsStore};
use tmrw_store::{Journal, Prune, Pruned, Writer};
use tmrw_tools::ShadowRepo;

use crate::trust::TrustStore;

/// The startup pass waits for the first turn to be well under way.
const STARTUP_DELAY: Duration = Duration::from_secs(20);

#[derive(Debug, Subcommand)]
pub enum DbCommand {
    /// Print the path of the journal
    Path,
    /// Check the integrity of the journal, and tell its schema version and size
    Check,
    /// Delete the sessions idle for longer than the retention period, keeping their metrics
    Prune {
        /// Days of retention; `cleanupPeriodDays` when absent
        #[arg(long, value_name = "N")]
        days: Option<u32>,
        /// List what would be deleted, delete nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Run a read-only SQL query and print one JSON object per row
    Query {
        sql: String,
    },
}

#[derive(Debug, Args)]
pub struct PurgeArgs {
    /// The project directory to purge; the current one when absent
    pub path: Option<PathBuf>,
    /// Choose the projects to purge from a list
    #[arg(short, long)]
    pub interactive: bool,
    /// Show what would be deleted without deleting it
    #[arg(long)]
    pub dry_run: bool,
    /// Do not ask for confirmation
    #[arg(short = 'y', long)]
    pub yes: bool,
}

/// The days the journal keeps a session: the managed settings of Claude Code, else `tmrw.jsonc`
/// when it sets the value, else the settings files of Claude Code, else 90.
pub fn period(cwd: &Path, vars: &HashMap<String, String>, dirs: &Dirs) -> RetentionPeriod {
    let read = |path: PathBuf| {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    };
    let home = vars.get("HOME").map(PathBuf::from);
    let claude = vars
        .get("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".claude")));
    let mut files: Vec<Value> = claude
        .into_iter()
        .filter_map(|dir| read(dir.join("settings.json")))
        .collect();
    files.extend(read(cwd.join(".claude").join("settings.json")));
    files.extend(read(cwd.join(".claude").join("settings.local.json")));
    let store = SettingsStore::open(Schema::builtin(), cwd, dirs.config());
    if let Ok(found) = store.get("cleanupPeriodDays", None)
        && matches!(found.origin(), Origin::Scopes(_))
        && let Some(days) = found.value()
    {
        files.push(json!({ "cleanupPeriodDays": days }));
    }
    let managed = read(PathBuf::from("/etc/claude-code/managed-settings.json"));
    RetentionPeriod::from_settings(&files, managed.as_ref())
}

/// Asks for the daily pass in the background once a session runs. A failure is the log's, not
/// the session's.
pub fn schedule(writer: &Writer, cwd: &Path, vars: &HashMap<String, String>, journal: &Path) {
    let Ok(dirs) = Dirs::from_vars(vars) else {
        return;
    };
    let days = period(cwd, vars, &dirs).days();
    let writer = writer.clone();
    let data = journal.parent().map(Path::to_path_buf);
    tokio::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        let now = jiff::Timestamp::now().as_millisecond();
        match writer.prune(Prune::older_than(days, now).daily()).await {
            Ok(pruned) => {
                if let Some(data) = data {
                    forget_shadows(&data, &pruned);
                }
            }
            Err(error) => tracing::warn!("journal retention failed: {error}"),
        }
    });
}

/// Removes the shadow repository of each project that has no session left.
fn forget_shadows(data: &Path, pruned: &Pruned) {
    let Ok(journal) = Journal::open_read_only(data.join("journal.db")) else {
        return;
    };
    let projects: BTreeSet<&str> = pruned.sessions.iter().map(|s| s.cwd.as_str()).collect();
    for project in projects {
        let mut left = false;
        let sql = format!(
            "SELECT 1 AS one FROM sessions WHERE cwd = '{}' LIMIT 1",
            project.replace('\'', "''")
        );
        if journal.query_rows(&sql, |_| left = true).is_ok() && !left {
            let repo = ShadowRepo::for_project(&data.join("shadow"), Path::new(project));
            let _ = std::fs::remove_dir_all(repo.git_dir());
        }
    }
}

/// `tmrw db`: 0, or 1 when the journal cannot be used.
pub async fn run_db(
    command: DbCommand,
    dirs: &Dirs,
    cwd: &Path,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let path = dirs.journal();
    let fail = |err: &mut dyn Write, what: &dyn std::fmt::Display| {
        let _ = writeln!(err, "Error: {what}");
        1
    };
    match command {
        DbCommand::Path => {
            let _ = writeln!(out, "{}", path.display());
            0
        }
        DbCommand::Check => match Journal::open_read_only(&path)
            .and_then(|journal| journal.health(&path))
        {
            Ok(health) => {
                let sound = health.integrity == ["ok"];
                let _ = writeln!(out, "integrity: {}", health.integrity.join("; "));
                let _ = writeln!(out, "schema version: {}", health.version);
                let _ = writeln!(out, "size: {} bytes", health.bytes);
                let _ = writeln!(out, "sessions: {}", health.sessions);
                i32::from(!sound)
            }
            Err(error) => fail(err, &format!("cannot read the journal: {error}")),
        },
        DbCommand::Query { sql } => {
            let mut broken = false;
            let result = Journal::open_read_only(&path).and_then(|journal| {
                journal.query_rows(&sql, |row| broken |= writeln!(out, "{row}").is_err())
            });
            match result {
                Ok(()) => i32::from(broken),
                Err(error) => fail(err, &error),
            }
        }
        DbCommand::Prune { days, dry_run } => {
            let days = days.unwrap_or_else(|| {
                let vars = std::env::vars().collect();
                period(cwd, &vars, dirs).days()
            });
            let writer = match Writer::start(&path) {
                Ok(writer) => writer,
                Err(error) => return fail(err, &format!("cannot open the journal: {error}")),
            };
            let now = jiff::Timestamp::now().as_millisecond();
            match writer
                .prune(Prune::older_than(days, now).dry_run(dry_run))
                .await
            {
                Ok(pruned) => {
                    if !dry_run {
                        forget_shadows(dirs.data(), &pruned);
                    }
                    report(&pruned, dry_run, out);
                    0
                }
                Err(error) => fail(err, &error),
            }
        }
    }
}

fn report(pruned: &Pruned, dry_run: bool, out: &mut impl Write) {
    let verb = if dry_run { "Would delete" } else { "Deleted" };
    let _ = writeln!(
        out,
        "{verb} {} sessions ({} rows, {} prompts).",
        pruned.sessions.len(),
        pruned.rows,
        pruned.prompts
    );
}

/// `tmrw purge`: erases what tmrw keeps for a project. 0, or 1 on failure.
pub async fn run_purge(
    args: PurgeArgs,
    dirs: &Dirs,
    cwd: &Path,
    input: &mut impl BufRead,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let path = dirs.journal();
    let projects = match args.interactive {
        true => match choose(&path, input, out) {
            Some(projects) => projects,
            None => return 0,
        },
        false => {
            let base = args.path.clone().unwrap_or_else(|| cwd.to_path_buf());
            vec![base.canonicalize().unwrap_or(base).to_string_lossy().into_owned()]
        }
    };
    let writer = match Writer::start(&path) {
        Ok(writer) => writer,
        Err(error) => {
            let _ = writeln!(err, "Error: cannot open the journal: {error}");
            return 1;
        }
    };
    for project in projects {
        let plan = match writer.prune(Prune::project(&project).dry_run(true)).await {
            Ok(plan) => plan,
            Err(error) => {
                let _ = writeln!(err, "Error: {error}");
                return 1;
            }
        };
        let _ = writeln!(out, "{project}");
        report(&plan, true, out);
        if args.dry_run {
            continue;
        }
        if !args.yes {
            let _ = write!(out, "Delete all local state for this project? [y/N] ");
            let _ = out.flush();
            let mut answer = String::new();
            let _ = input.read_line(&mut answer);
            if !matches!(answer.trim(), "y" | "Y" | "yes") {
                let _ = writeln!(out, "Skipped.");
                continue;
            }
        }
        match writer.prune(Prune::project(&project)).await {
            Ok(done) => {
                let repo = ShadowRepo::for_project(&dirs.data().join("shadow"), Path::new(&project));
                let _ = std::fs::remove_dir_all(repo.git_dir());
                let _ = TrustStore::in_dir(dirs.config()).forget(Path::new(&project));
                report(&done, false, out);
            }
            Err(error) => {
                let _ = writeln!(err, "Error: {error}");
                return 1;
            }
        }
    }
    0
}

/// Lists the projects of the journal and reads the numbers of those to purge.
fn choose(path: &Path, input: &mut impl BufRead, out: &mut impl Write) -> Option<Vec<String>> {
    let mut found: Vec<(String, i64)> = Vec::new();
    Journal::open_read_only(path)
        .and_then(|journal| {
            journal.query_rows(
                "SELECT cwd, COUNT(*) AS n FROM sessions WHERE parent_id IS NULL GROUP BY cwd ORDER BY cwd",
                |row| {
                    if let (Some(cwd), Some(n)) = (row["cwd"].as_str(), row["n"].as_i64()) {
                        found.push((cwd.to_owned(), n));
                    }
                },
            )
        })
        .ok()?;
    if found.is_empty() {
        let _ = writeln!(out, "No project to purge.");
        return None;
    }
    for (index, (cwd, n)) in found.iter().enumerate() {
        let _ = writeln!(out, "{:>3}. {cwd} ({n} sessions)", index + 1);
    }
    let _ = write!(out, "Projects to purge (numbers separated by spaces): ");
    let _ = out.flush();
    let mut line = String::new();
    let _ = input.read_line(&mut line);
    let chosen: Vec<String> = line
        .split_whitespace()
        .filter_map(|word| word.parse::<usize>().ok())
        .filter_map(|n| found.get(n.checked_sub(1)?).map(|(cwd, _)| cwd.clone()))
        .collect();
    (!chosen.is_empty()).then_some(chosen)
}
