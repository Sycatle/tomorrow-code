//! `tmrw-perf`: measures, and guards, the performance of `tmrw`. Run it through
//! `bench/perf.sh`; see the crate documentation for what is measured.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde::Deserialize;
use tmrw::bench::perf;
use tmrw_perf::alloc::Counting;
use tmrw_perf::friction::{self, Friction};
use tmrw_perf::instr::Instructions;
use tmrw_perf::report::{
    FirstInput, Meta, Report, SCHEMA, Status, compare, render_hot, render_rows, render_summary,
};
use tmrw_perf::{daemon, hot, load, tool_block, tui, web};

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
    /// Runs the micro-benches and the peak allocation only, and prints them
    Hot,
    /// Prints the size of the block of tools a request sends, tool by tool
    Tools,
    /// The questions the permissions put in a scripted session, against the committed reference
    Friction {
        #[command(subcommand)]
        action: FrictionAction,
    },
    /// Measures, compares with the baseline, exits non-zero on a missed target or a regression
    Check {
        #[command(flatten)]
        measure: Measure,
        /// The committed reference
        #[arg(long, default_value = "bench/baseline/perf.json")]
        baseline: PathBuf,
        /// Allowed growth of retired instructions, memory and allocator figures, in percent
        #[arg(long, default_value_t = 5.0)]
        tolerance: f64,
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
    /// One measure of the web server in this process; run by the others, which read its JSON
    #[command(hide = true)]
    WebPoint,
    /// One measure of the terminal screen in this process; run by the others, which read its JSON
    #[command(hide = true)]
    TuiPoint,
}

#[derive(Subcommand)]
enum FrictionAction {
    /// Plays the corpus and exits non-zero when it asks or refuses more than the baseline
    Check {
        #[arg(long, default_value = FRICTION_BASELINE)]
        baseline: PathBuf,
    },
    /// Plays the corpus and writes the baseline
    Baseline {
        #[arg(long, default_value = FRICTION_BASELINE)]
        baseline: PathBuf,
    },
    /// Prints the allow rules that would have spared the questions
    Suggest,
}

const FRICTION_BASELINE: &str = "bench/baseline/friction.json";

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
            let instructions = Instructions::open()?;
            // The runtime of `tmrw` itself.
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(workers)
                .enable_time()
                .build()
                .map_err(|error| error.to_string())?;
            let point = runtime.block_on(load::run_point(instructions, sessions, turns))?;
            println!(
                "{}",
                serde_json::to_string(&point).map_err(|error| error.to_string())?
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::TuiPoint => {
            println!(
                "{}",
                serde_json::to_string(&tui::run_point()).map_err(|error| error.to_string())?
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::WebPoint => {
            let footprint = web::run_point()?;
            println!(
                "{}",
                serde_json::to_string(&footprint).map_err(|error| error.to_string())?
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Friction { action } => friction_run(action),
        Command::Tools => {
            print!("{}", tool_block::render(&tool_block::measure()));
            Ok(ExitCode::SUCCESS)
        }
        Command::Hot => {
            if cfg!(debug_assertions) {
                return Err("build with --release: a debug build measures nothing useful".into());
            }
            let micro = hot::run_all()?;
            print!("{}", render_hot(&micro, &hot::peaks()));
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
            report.known_misses = read_known_misses(&baseline);
            write_report(&baseline, &report)?;
            print!("{}", render_summary(&report));
            println!("\nbaseline written to {}", baseline.display());
            Ok(ExitCode::SUCCESS)
        }
        Command::Check {
            measure,
            baseline,
            tolerance,
        } => {
            let reference = read(&baseline)?;
            if reference.schema != SCHEMA {
                return Err(format!(
                    "{} has schema {}, this build writes {SCHEMA}: refresh it with `bench/perf.sh baseline`",
                    baseline.display(),
                    reference.schema
                ));
            }
            let report = collect(&measure)?;
            write_json(&measure, &report)?;
            print!("{}", render_summary(&report));
            let rows = compare(&report.metrics(), &reference, tolerance);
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
                .filter(|row| row.status == Status::Improved)
                .count();
            if fresh > 0 {
                println!(
                    "note: {fresh} instruction, memory or allocator metrics improved over the baseline; refresh it with `bench/perf.sh baseline`"
                );
            }
            if failed > 0 {
                println!("FAILED: {failed} metrics missed a target or regressed");
                return Ok(ExitCode::FAILURE);
            }
            println!("OK: no target missed, no regression");
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn collect(measure: &Measure) -> Result<Report, String> {
    if cfg!(debug_assertions) {
        return Err("build with --release: a debug build measures nothing useful".into());
    }
    // Fail early and clearly, before minutes of measurement, when the counter is unavailable.
    Instructions::open()?;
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
    eprintln!("web server");
    let web = web::run_points(measure.runs)?;
    eprintln!("terminal screen");
    let tui = tui::run_points(measure.runs)?;
    eprintln!("daemon sessions");
    let daemon = daemon::run(&tmrw_bin)
        .map_err(|error| eprintln!("daemon bench skipped: {error}"))
        .ok();
    eprintln!("micro-benches");
    let micro = hot::run_all()?;
    let peaks = hot::peaks();
    Ok(Report {
        schema: SCHEMA,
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
        peaks,
        web: Some(web),
        tui: Some(tui),
        daemon,
        not_measurable: not_measurable(),
        known_misses: Default::default(),
    })
}

/// What the current architecture cannot measure yet. Kept in the report so the baseline says it.
fn not_measurable() -> Vec<String> {
    [
        "Per-session private memory: the figures are the growth of the whole process divided by the session count; the allocator does not attribute bytes to a session.",
        "Interactive first input: only `tmrw -p` waiting on stdin is timed, not the TUI.",
    ]
    .map(String::from)
    .to_vec()
}

fn read(path: &Path) -> Result<Report, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| {
        format!(
            "{}: {error} (a baseline of an older schema: refresh it with `bench/perf.sh baseline`)",
            path.display()
        )
    })
}

/// The waivers of an existing baseline, whatever its schema: a format change must not lose them.
fn read_known_misses(path: &Path) -> BTreeMap<String, String> {
    #[derive(Deserialize)]
    struct Waivers {
        #[serde(default)]
        known_misses: BTreeMap<String, String>,
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Waivers>(&text).ok())
        .map(|waivers| waivers.known_misses)
        .unwrap_or_default()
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

fn friction_run(action: FrictionAction) -> Result<ExitCode, String> {
    let project = tempfile::tempdir().map_err(|error| error.to_string())?;
    let played = friction::play(project.path());
    match action {
        FrictionAction::Suggest => {
            print!(
                "{}",
                friction::render_suggestions(&friction::suggest(project.path()))
            );
            Ok(ExitCode::SUCCESS)
        }
        FrictionAction::Baseline { baseline } => {
            let text = serde_json::to_string_pretty(&played).map_err(|error| error.to_string())?;
            if let Some(dir) = baseline.parent() {
                std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
            }
            std::fs::write(&baseline, text + "\n")
                .map_err(|error| format!("cannot write {}: {error}", baseline.display()))?;
            print!("{}", played.render());
            Ok(ExitCode::SUCCESS)
        }
        FrictionAction::Check { baseline } => {
            let text = std::fs::read_to_string(&baseline)
                .map_err(|error| format!("cannot read {}: {error}", baseline.display()))?;
            let reference: Friction = serde_json::from_str(&text)
                .map_err(|error| format!("{}: {error}", baseline.display()))?;
            print!("{}", played.render());
            let regressions = played.regressions(&reference);
            for line in &regressions {
                eprintln!("regression: {line}");
            }
            Ok(if regressions.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
    }
}
