use serde::Serialize;

use super::TaskRun;
use super::harness::{Harness, Metrics};
use super::perf::Perf;

#[derive(Debug, Serialize)]
pub struct Report {
    pub claude_version: Option<String>,
    pub runs: Vec<TaskRun>,
    pub perf: Option<Perf>,
    pub perf_error: Option<String>,
    pub skipped_unvalidated: Vec<String>,
}

pub fn render(report: &Report) -> String {
    let mut out = String::new();
    let mut rows = vec![
        [
            "task",
            "harness",
            "pass",
            "input",
            "output",
            "cache read",
            "cache write",
            "cost",
            "time",
            "tool err",
            "hit",
        ]
        .map(String::from),
    ];
    rows.extend(report.runs.iter().map(row));
    out.push_str(&table(&rows, 3));

    let mut totals = vec![
        [
            "harness",
            "passed",
            "input",
            "output",
            "cache read",
            "cache write",
            "cost",
            "time",
            "tool err",
            "hit",
        ]
        .map(String::from),
    ];
    for harness in [Harness::Tmrw, Harness::Claude] {
        let runs = report
            .runs
            .iter()
            .filter(|run| run.harness == harness)
            .collect::<Vec<_>>();
        if !runs.is_empty() {
            totals.push(total_row(harness, &runs));
        }
    }
    out.push_str("\nTotals\n");
    out.push_str(&table(&totals, 1));

    out.push_str("\nPerf of tmrw (targets: first input <= 50 ms, memory <= 10 MiB)\n");
    match (&report.perf, &report.perf_error) {
        (Some(perf), _) => out.push_str(&perf_lines(perf)),
        (None, Some(error)) => out.push_str(&format!("  not measured: {error}\n")),
        (None, None) => out.push_str("  skipped\n"),
    }

    let notes = notes(report);
    if !notes.is_empty() {
        out.push_str("\nNotes\n");
        out.extend(notes.iter().map(|note| format!("  {note}\n")));
    }
    out
}

fn row(run: &TaskRun) -> [String; 11] {
    let cache = if run.cached { " (cache)" } else { "" };
    let pass = match (&run.error, run.passed) {
        (Some(_), _) => "ERROR",
        (None, true) => "pass",
        (None, false) => "FAIL",
    };
    let [input, output, read, write, cost, errors, hit] = metrics_cells(run.metrics.as_ref());
    [
        run.task.clone(),
        format!("{}{cache}", run.harness.name()),
        pass.into(),
        input,
        output,
        read,
        write,
        cost,
        seconds(run.duration_ms),
        errors,
        hit,
    ]
}

fn metrics_cells(metrics: Option<&Metrics>) -> [String; 7] {
    let Some(metrics) = metrics else {
        return std::array::from_fn(|_| "-".into());
    };
    [
        metrics.input_tokens.to_string(),
        metrics.output_tokens.to_string(),
        metrics.cache_read_tokens.to_string(),
        metrics.cache_write_tokens.to_string(),
        cost(metrics.cost_usd, metrics.cost_estimated),
        metrics.tool_errors.to_string(),
        percent(metrics.cache_hit_rate()),
    ]
}

fn total_row(harness: Harness, runs: &[&TaskRun]) -> [String; 10] {
    let measured = runs
        .iter()
        .filter_map(|run| run.metrics.as_ref())
        .collect::<Vec<_>>();
    let sum =
        |field: fn(&Metrics) -> u64| measured.iter().map(|metrics| field(metrics)).sum::<u64>();
    let all = Metrics {
        input_tokens: sum(|m| m.input_tokens),
        output_tokens: sum(|m| m.output_tokens),
        cache_read_tokens: sum(|m| m.cache_read_tokens),
        cache_write_tokens: sum(|m| m.cache_write_tokens),
        tool_errors: sum(|m| m.tool_errors),
        cost_usd: measured.iter().map(|metrics| metrics.cost_usd).sum(),
        cost_estimated: measured.iter().any(|metrics| metrics.cost_estimated),
        ..Metrics::default()
    };
    let passed = runs
        .iter()
        .filter(|run| run.passed && run.error.is_none())
        .count();
    let [input, output, read, write, cost, errors, hit] = metrics_cells(Some(&all));
    [
        harness.name().into(),
        format!("{passed}/{}", runs.len()),
        input,
        output,
        read,
        write,
        cost,
        seconds(runs.iter().map(|run| run.duration_ms).sum()),
        errors,
        hit,
    ]
}

fn perf_lines(perf: &Perf) -> String {
    let flag = |over: bool| if over { "  OVER TARGET" } else { "  ok" };
    let mib = |kib: Option<u64>| match kib {
        Some(kib) => format!("{:.1} MiB", kib as f64 / 1024.0),
        None => "not available".into(),
    };
    let memory = match perf.private_kib {
        Some(_) => format!(
            "{}{} (peak resident set, shared binary pages included: {})",
            mib(perf.private_kib),
            flag(perf.rss_over_target()),
            mib(perf.peak_rss_kib)
        ),
        None => mib(None),
    };
    format!(
        "  first input, cold: {:.1} ms{}\n  first input, median of {}: {:.1} ms\n  memory per session (anonymous): {memory}\n",
        perf.cold_start_ms,
        flag(perf.start_over_target()),
        perf.runs,
        perf.median_start_ms,
    )
}

fn notes(report: &Report) -> Vec<String> {
    let mut notes = report
        .runs
        .iter()
        .filter_map(|run| {
            Some(format!(
                "{} {}: {}",
                run.task,
                run.harness.name(),
                run.error.as_ref()?
            ))
        })
        .collect::<Vec<_>>();
    if report
        .runs
        .iter()
        .any(|run| run.metrics.as_ref().is_some_and(|m| m.cost_estimated))
    {
        notes.push("~ cost: the harness reported none, estimated from list prices".into());
    }
    if let Some(version) = &report.claude_version {
        notes.push(format!("claude {version}: results are cached per version"));
    }
    if !report.skipped_unvalidated.is_empty() {
        notes.push(format!(
            "not validated, skipped (--include-unvalidated): {}",
            report.skipped_unvalidated.join(", ")
        ));
    }
    notes
}

fn cost(usd: f64, estimated: bool) -> String {
    format!("{}${usd:.3}", if estimated { "~" } else { "" })
}

fn percent(rate: Option<f64>) -> String {
    rate.map_or("-".into(), |rate| format!("{:.0}%", rate * 100.0))
}

fn seconds(ms: u64) -> String {
    format!("{:.1}s", ms as f64 / 1000.0)
}

/// The first `left` columns are text, left aligned; the others are numbers.
fn table<const N: usize>(rows: &[[String; N]], left: usize) -> String {
    let widths: [usize; N] = std::array::from_fn(|column| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    });
    rows.iter()
        .map(|row| {
            let cells = (0..N).map(|column| {
                let cell = &row[column];
                let width = widths[column];
                if column < left {
                    format!("{cell:<width$}")
                } else {
                    format!("{cell:>width$}")
                }
            });
            format!("{}\n", cells.collect::<Vec<_>>().join("  ").trim_end())
        })
        .collect()
}
