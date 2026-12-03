//! `tmrw bench`: tmrw against `claude -p` on the corpus of `bench/corpus.jsonl` (ADR 0013).
//!
//! Each task runs once per harness in a throwaway git worktree at the task's parent commit:
//! `setup`, the agent with the task statement as prompt, then the test files of the reference
//! commit and the `oracle`. Both harnesses are driven as `<bin> -p --output-format stream-json`
//! subprocesses and read from their `result` line. The results of `claude` are cached per
//! `claude --version`, model and turn limit; `tmrw` is always run.
//!
//! The perf targets (first input in 50 ms, 10 MiB) are measured on the `tmrw` binary and flagged
//! when exceeded, without failing the run. The blocking version is the performance guard of the
//! `tmrw-perf` crate (load bench, hot-path micro-benches, committed baseline): run
//! `bench/perf.sh` before every merge. It reuses [`perf::measure`] for the first-input figures.

mod cache;
mod corpus;
mod exec;
mod harness;
pub mod perf;
pub mod plugin_eval;
mod report;
mod runner;
pub mod skill_eval;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Args as ClapArgs;
use serde::{Deserialize, Serialize};

use cache::Cache;
use harness::{Harness, Metrics};
use report::Report;

#[derive(Debug, ClapArgs)]
pub struct Args {
    /// The corpus manifest
    #[arg(long, default_value = "bench/corpus.jsonl")]
    pub corpus: PathBuf,

    /// Only these task ids, comma-separated
    #[arg(long, value_delimiter = ',')]
    pub tasks: Vec<String>,

    /// Only tasks carrying every tag: kind, language, size or repository name. Repeatable
    #[arg(long, value_delimiter = ',')]
    pub tag: Vec<String>,

    /// Also run the tasks `bench/validate.sh` has not confirmed
    #[arg(long)]
    pub include_unvalidated: bool,

    /// The harnesses to run, comma-separated
    #[arg(long, value_enum, value_delimiter = ',', default_values_t = [Harness::Tmrw, Harness::Claude])]
    pub harness: Vec<Harness>,

    /// Passed to both harnesses as `--model`
    #[arg(long)]
    pub model: Option<String>,

    /// Passed to both harnesses as `--max-turns`
    #[arg(long, value_name = "N")]
    pub max_turns: Option<u32>,

    /// Seconds allowed to each of setup, agent and oracle
    #[arg(long, value_name = "SECONDS", default_value_t = 1800)]
    pub timeout: u64,

    /// The tmrw of the B version of the prompt, for the `tmrw-b` harness [default: --tmrw-bin]
    #[arg(long)]
    pub tmrw_bin_b: Option<String>,

    /// Text appended to the system prompt of the `tmrw-b` harness: the B version of the A/B
    #[arg(long, value_name = "FILE")]
    pub prompt_b_file: Option<PathBuf>,

    /// Runs the `tmrw-b` harness with `--advisor <MODEL>`: the advisor tool against the Router alone
    #[arg(long, value_name = "MODEL")]
    pub advisor_b: Option<String>,

    /// The tmrw to measure; this binary by default
    #[arg(long)]
    pub tmrw_bin: Option<String>,

    #[arg(long, default_value = "claude")]
    pub claude_bin: String,

    /// The `codex` binary of the `codex` harness (`codex exec --json`)
    #[arg(long, default_value = "codex")]
    pub codex_bin: String,

    /// Local clones of the corpus repositories [default: $BENCH_WORKSPACE or ~/Workspace]
    #[arg(long)]
    pub workspace: Option<PathBuf>,

    /// Result cache and clones [default: $XDG_CACHE_HOME/tmrw/bench or ~/.cache/tmrw/bench]
    #[arg(long)]
    pub cache_dir: Option<PathBuf>,

    /// Run `claude` again and overwrite its cached results
    #[arg(long)]
    pub refresh: bool,

    /// Starts of tmrw to time for the perf figures
    #[arg(long, value_name = "N", default_value_t = 5)]
    pub perf_runs: usize,

    /// Skip the perf measure
    #[arg(long)]
    pub no_perf: bool,

    /// Also write the report as JSON to this file
    #[arg(long)]
    pub json: Option<PathBuf>,
}

/// The outcome of one task with one harness.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRun {
    pub task: String,
    pub harness: Harness,
    /// The oracle succeeded and every named test ran.
    pub passed: bool,
    /// Wall time of the agent.
    pub duration_ms: u64,
    pub metrics: Option<Metrics>,
    /// The bench could not complete the run (setup, agent crash, timeout).
    pub error: Option<String>,
    /// Taken from the cache instead of run.
    #[serde(default)]
    pub cached: bool,
}

pub fn run(args: Args) -> ExitCode {
    match collect(&args).and_then(|report| output(&args, &report)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("Error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn output(args: &Args, report: &Report) -> Result<(), String> {
    print!("{}", report::render(report));
    let Some(path) = &args.json else {
        return Ok(());
    };
    let text = serde_json::to_string_pretty(report).map_err(|error| error.to_string())?;
    std::fs::write(path, text).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn collect(args: &Args) -> Result<Report, String> {
    let selection = corpus::select(
        corpus::load(&args.corpus)?,
        &args.tasks,
        &args.tag,
        args.include_unvalidated,
    )?;
    if selection.tasks.is_empty() {
        return Err("no task matches the filters".into());
    }

    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let cache_dir = args.cache_dir.clone().unwrap_or_else(|| {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"))
            .join("tmrw")
            .join("bench")
    });
    let tmrw_bin = match &args.tmrw_bin {
        Some(bin) => bin.clone(),
        None => std::env::current_exe()
            .map_err(|error| format!("cannot locate this binary, pass --tmrw-bin: {error}"))?
            .to_string_lossy()
            .into_owned(),
    };
    let config = runner::Config {
        tmrw_bin_b: args.tmrw_bin_b.clone().unwrap_or_else(|| tmrw_bin.clone()),
        prompt_b_file: args.prompt_b_file.clone(),
        advisor_b: args.advisor_b.clone(),
        tmrw_bin,
        claude_bin: args.claude_bin.clone(),
        codex_bin: args.codex_bin.clone(),
        model: args.model.clone(),
        max_turns: args.max_turns,
        timeout: Duration::from_secs(args.timeout),
        workspace: args.workspace.clone().unwrap_or_else(|| {
            std::env::var_os("BENCH_WORKSPACE")
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("Workspace"))
        }),
        clones: cache_dir.join("repos"),
    };

    let (perf, perf_error) = match (
        args.no_perf,
        perf::measure(&config.tmrw_bin, args.perf_runs),
    ) {
        (true, _) => (None, None),
        (false, Ok(perf)) => (Some(perf), None),
        (false, Err(error)) => (None, Some(error)),
    };

    let cache = args.harness.contains(&Harness::Claude).then(|| {
        Cache::open(
            &cache_dir,
            &config.claude_bin,
            config.model.as_deref(),
            config.max_turns,
        )
    });
    let claude_version = cache
        .as_ref()
        .and_then(|cache| cache.as_ref())
        .map(|(_, version)| version.clone());
    let claude_cache = cache
        .as_ref()
        .and_then(|cache| cache.as_ref())
        .map(|(cache, _)| cache);

    let total = selection.tasks.len() * args.harness.len();
    let mut runs = Vec::new();
    for task in &selection.tasks {
        for &harness in &args.harness {
            eprintln!(
                "[{}/{total}] {} {}",
                runs.len() + 1,
                harness.name(),
                task.id
            );
            let cached = claude_cache
                .filter(|_| harness == Harness::Claude && !args.refresh)
                .and_then(|cache| cache.get(&task.id));
            let run = cached.unwrap_or_else(|| runner::run(&config, task, harness));
            if let (Harness::Claude, Some(cache), false) = (harness, claude_cache, run.cached)
                && let Err(error) = cache.put(&run)
            {
                eprintln!("Warning: cannot cache {}: {error}", run.task);
            }
            runs.push(run);
        }
    }

    Ok(Report {
        claude_version,
        runs,
        perf,
        perf_error,
        skipped_unvalidated: selection.skipped_unvalidated,
    })
}

#[cfg(test)]
mod tests;
