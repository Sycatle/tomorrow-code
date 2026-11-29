//! `tmrw-perf`: measures, and guards, the performance of `tmrw`. Run it through
//! `bench/perf.sh`; see the crate documentation for what is measured.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use tmrw::bench::perf;
use tmrw_perf::alloc::Counting;
use tmrw_perf::report::{
    self, FirstInput, Meta, Report, Status, Tolerance, compare, keep_best, render_rows,
    render_summary,
};
use tmrw_perf::{hot, load};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[derive(Parser)]
#[command(about = "Load bench, micro-benches and the local performance guard of tmrw")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Measures and prints the summary
    Run(Measure),
    /// Measures, compares with the baseline, exits non-zero on a missed target or a regression
    Check {
        #[command(flatten)]
        measure: Measure,
        /// The committed reference
        #[arg(long, default_value = "bench/baseline/perf.json")]
        baseline: PathBuf,
        /// Allowed growth of memory and allocator figures, in percent
        #[arg(long, default_value_t = 5.0)]
        tolerance: f64,
        /// Allowed growth of wall-clock figures, in percent
        #[arg(long, default_value_t = 5.0)]
        time_tolerance: f64,
        /// Measurements allowed when only wall-clock figures fail: the fastest value of each counts
        #[arg(long, default_value_t = 3)]
        attempts: usize,
    },
    /// Measures and writes the baseline, keeping the `known_misses` of the previous one
    Baseline {
        #[command(flatten)]
        measure: Measure,
        /// The file to write
        #[arg(long, default_value = "bench/baseline/perf.json")]
        baseline: PathBuf,
    },
    /// One load point in this process; run by the others, which read its JSON
    #[command(hide = true)]
    Point {
        #[arg(long)]
        sessions: usize,
        #[arg(long)]
        turns: usize,
    },
}

#[derive(Args, Clone)]
struct Measure {
    /// Concurrent sessions of every load point
    #[arg(long, default_value_t = 50)]
    sessions: usize,
    /// Turns of history, one load point each
    #[arg(long, value_delimiter = ',', default_values_t = [0, 1000, 2500, 5000, 10000])]
    turns: Vec<usize>,
    /// Runs of every load point and of the first-input measure; medians are kept
    #[arg(long, default_value_t = 3)]
    runs: usize,
    /// The tmrw to time at first input [default: the `tmrw` next to this binary]
    #[arg(long)]
    tmrw_bin: Option<PathBuf>,
    /// Also write the report as JSON to this file
    #[arg(long)]
    json: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("Error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<ExitCode, String> {
    match command {
        Command::Point { sessions, turns } => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .map_err(|error| error.to_string())?;
            let point = runtime.block_on(load::run_point(sessions, turns))?;
            println!(
                "{}",
                serde_json::to_string(&point).map_err(|error| error.to_string())?
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Run(measure) => {
            let report = collect(&measure)?;
            write_json(&measure, &report)?;
            print!("{}", render_summary(&report));
            Ok(ExitCode::SUCCESS)
        }
        Command::Baseline { measure, baseline } => {
            let mut report = collect(&measure)?;
            report.known_misses = read(&baseline)
                .map(|old| old.known_misses)
                .unwrap_or_default();
            write_report(&baseline, &report)?;
            print!("{}", render_summary(&report));
            println!("\nbaseline written to {}", baseline.display());
            Ok(ExitCode::SUCCESS)
        }
        Command::Check {
            measure,
            baseline,
            tolerance,
            time_tolerance,
            attempts,
        } => {
            let reference = read(&baseline)?;
            let tolerance = Tolerance {
                deterministic_pct: tolerance,
                time_pct: time_tolerance,
            };
            let report = collect(&measure)?;
            write_json(&measure, &report)?;
            print!("{}", render_summary(&report));
            let mut metrics = report.metrics();
            let mut rows = compare(&metrics, &reference, tolerance);
            let mut measured = 1;
            // Noise only adds time: when nothing but wall-clock figures fails, measure again and
            // keep the fastest value of each. Memory and allocator figures are never retried.
            while measured < attempts.max(1)
                && rows.iter().any(report::Row::fails)
                && rows
                    .iter()
                    .filter(|row| row.fails())
                    .all(|row| row.metric.unit.is_time())
            {
                measured += 1;
                eprintln!("wall-clock figures regress: measuring again ({measured}/{attempts})");
                keep_best(&mut metrics, &collect(&measure)?.metrics());
                rows = compare(&metrics, &reference, tolerance);
            }
            println!("\n{}", render_rows(&rows));
            for (id, reason) in &reference.known_misses {
                let met = rows.iter().any(|row| {
                    row.metric.id == *id && row.status != Status::Waived && !row.fails()
                });
                if met {
                    println!(
                        "note: {id} meets its target now; drop its known_misses entry ({reason})"
                    );
                }
            }
            let failed = rows.iter().filter(|row| row.fails()).count();
            let fresh = rows
                .iter()
                .filter(|row| row.status == Status::Improved && !row.metric.unit.is_time())
                .count();
            if fresh > 0 {
                println!(
                    "note: {fresh} memory or allocator metrics improved over the baseline; refresh it with `bench/perf.sh baseline`"
                );
            }
            if failed > 0 {
                println!(
                    "FAILED: {failed} metrics missed a target or regressed ({measured} measurement(s))"
                );
                return Ok(ExitCode::FAILURE);
            }
            println!("OK: no target missed, no regression ({measured} measurement(s))");
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn collect(measure: &Measure) -> Result<Report, String> {
    if cfg!(debug_assertions) {
        return Err("build with --release: a debug build measures nothing useful".into());
    }
    let tmrw_bin = match &measure.tmrw_bin {
        Some(bin) => bin.clone(),
        None => std::env::current_exe()
            .map_err(|error| error.to_string())?
            .with_file_name("tmrw"),
    };
    let first_input = perf::measure(&tmrw_bin.to_string_lossy(), measure.runs.max(5))
        .map(|perf| FirstInput::from(&perf))?;
    let load = load::run_points(
        measure.sessions,
        &measure.turns,
        measure.runs,
        &mut |line| {
            eprintln!("{line}");
        },
    )?;
    eprintln!("micro-benches");
    let micro = hot::run_all();
    Ok(Report {
        schema: 1,
        meta: Meta {
            commit: git(&["describe", "--always", "--dirty"]),
            load_average: load_average(),
            cpus: std::thread::available_parallelism().map_or(1, usize::from),
            sessions: measure.sessions,
            runs: measure.runs,
        },
        first_input: Some(first_input),
        load,
        micro,
        not_measurable: not_measurable(),
        known_misses: Default::default(),
    })
}

/// What the current architecture cannot measure yet. Kept in the report so the baseline says it.
fn not_measurable() -> Vec<String> {
    [
        "Isolated per-session private memory (before #55): tmrw-core shares one ToolRegistry and one event channel across sessions, so per-session figures are the growth of the whole process divided by the session count, and one session cannot be run, cancelled or measured alone.",
        "Per-session event channels and backpressure (before #55): all sessions emit into one 256-slot channel drained by the bench.",
        "Multi-thread runtime and blocking I/O off the executor (before #57): the core runs on current_thread, so scheduling latency under 50 concurrent turns is the single-thread latency.",
        "Journaling inside a turn (before #56): the core does not journal; journal append is micro-benched alone, with its per-append fsync, and not in the 50-session load.",
        "Memory bounded by the projected context (before #58-#59): the whole history stays resident, so the 10,000-turn figures are the cost of unbounded history.",
        "Interactive first input: only `tmrw -p` waiting on stdin is timed, not the TUI.",
    ]
    .map(String::from)
    .to_vec()
}

fn read(path: &Path) -> Result<Report, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
}

fn write_json(measure: &Measure, report: &Report) -> Result<(), String> {
    measure
        .json
        .as_deref()
        .map_or(Ok(()), |path| write_report(path, report))
}

fn write_report(path: &Path, report: &Report) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    }
    let text = serde_json::to_string_pretty(report).map_err(|error| error.to_string())?;
    std::fs::write(path, text + "\n")
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn git(args: &[&str]) -> String {
    std::process::Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map_or_else(
            || "unknown".into(),
            |output| String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        )
}

fn load_average() -> [f64; 3] {
    let text = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    let mut values = text
        .split_whitespace()
        .take(3)
        .map(|value| value.parse().unwrap_or(0.0));
    [0; 3].map(|_| values.next().unwrap_or(0.0))
}
