use std::collections::BTreeMap;

use serde::Serialize;

use super::TaskRun;
use super::harness::{Harness, Metrics, warm_hit_rate};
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
    for harness in [
        Harness::Tmrw,
        Harness::TmrwB,
        Harness::Claude,
        Harness::Codex,
    ] {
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

    let ab = ab_rows(report);
    if ab.len() > 1 {
        out.push_str(
            "\nPrompt A/B (tmrw = A, tmrw-b = B; over-tooling = re-reads and tool errors per 100 calls)\n",
        );
        out.push_str(&table(&ab, 1));
    }

    let cache = cache_rows(report);
    if cache.len() > 1 {
        out.push_str(
            "\nPrompt cache per call (warm = calls after the first; target: >= 90% read)\n",
        );
        out.push_str(&table(&cache, 1));
    }

    let judge = judge_rows(report);
    if judge.len() > 1 {
        out.push_str("\nJudge of the gray zone per run (opinions by decision, latency, cost)\n");
        out.push_str(&table(&judge, 2));
    }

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

/// The two versions of the prompt side by side: success, cost, warm cache hit and over-tooling.
/// Empty but for the header unless both versions ran. The first row is the header.
fn ab_rows(report: &Report) -> Vec<[String; 5]> {
    let mut rows = vec![["version", "passed", "cost", "hit", "over-tooling"].map(String::from)];
    let versions = [Harness::Tmrw, Harness::TmrwB];
    let ran = |harness: Harness| report.runs.iter().any(|run| run.harness == harness);
    if !versions.into_iter().all(ran) {
        return rows;
    }
    for harness in versions {
        let runs = report
            .runs
            .iter()
            .filter(|run| run.harness == harness)
            .collect::<Vec<_>>();
        let measured = runs
            .iter()
            .filter_map(|run| run.metrics.as_ref())
            .collect::<Vec<_>>();
        let passed = runs
            .iter()
            .filter(|run| run.passed && run.error.is_none())
            .count();
        let calls: u64 = measured.iter().map(|m| m.tool_calls).sum();
        let waste: u64 = measured.iter().map(|m| m.rereads + m.tool_errors).sum();
        let warm = measured
            .iter()
            .flat_map(|m| m.warm_calls().iter().copied())
            .collect::<Vec<_>>();
        rows.push([
            harness.name().into(),
            format!("{passed}/{}", runs.len()),
            cost(
                measured.iter().map(|m| m.cost_usd).sum(),
                measured.iter().any(|m| m.cost_estimated),
            ),
            percent(warm_hit_rate(&warm)),
            if calls == 0 {
                "-".into()
            } else {
                format!("{:.1}", waste as f64 * 100.0 / calls as f64)
            },
        ]);
    }
    rows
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

/// One row per harness whose runs have per-call usage: the base of the cache rate and of the cost
/// per run in input tokens that the next lots of the context engine are compared to (ADR 0018).
/// The first row is the header.
fn cache_rows(report: &Report) -> Vec<[String; 6]> {
    let mut rows = vec![
        [
            "harness",
            "runs",
            "calls",
            "warm hit",
            "input-equivalent tokens per run",
            "misses",
        ]
        .map(String::from),
    ];
    for harness in [Harness::Tmrw, Harness::Claude, Harness::Codex] {
        let measured = report
            .runs
            .iter()
            .filter(|run| run.harness == harness)
            .filter_map(|run| run.metrics.as_ref())
            .filter(|metrics| !metrics.cache_turns.is_empty())
            .collect::<Vec<_>>();
        if measured.is_empty() {
            continue;
        }
        let warm = measured
            .iter()
            .flat_map(|metrics| metrics.warm_calls().iter().copied())
            .collect::<Vec<_>>();
        let equivalent = measured
            .iter()
            .map(|metrics| metrics.equivalent_input_tokens)
            .sum::<Option<f64>>()
            .map_or("-".into(), |tokens| {
                format!("{:.0}", tokens / measured.len() as f64)
            });
        let mut causes = BTreeMap::<&str, u64>::new();
        for (cause, count) in measured.iter().flat_map(|metrics| &metrics.miss_causes) {
            *causes.entry(cause).or_default() += count;
        }
        let causes = causes
            .iter()
            .map(|(cause, count)| format!("{cause} x{count}"))
            .collect::<Vec<_>>();
        rows.push([
            harness.name().into(),
            measured.len().to_string(),
            measured
                .iter()
                .map(|metrics| metrics.cache_turns.len())
                .sum::<usize>()
                .to_string(),
            percent(warm_hit_rate(&warm)),
            equivalent,
            if causes.is_empty() {
                "-".into()
            } else {
                causes.join(", ")
            },
        ]);
    }
    rows
}

/// One row per run the judge gave opinions in: how many by decision, the time they took in all
/// and at most, and their cost. The first row is the header.
fn judge_rows(report: &Report) -> Vec<[String; 9]> {
    let mut rows = vec![
        [
            "task", "harness", "allow", "deny", "ask", "failed", "time", "max", "cost",
        ]
        .map(String::from),
    ];
    for run in &report.runs {
        let Some(judge) = run
            .metrics
            .as_ref()
            .map(|metrics| &metrics.judge)
            .filter(|judge| judge.opinions() > 0)
        else {
            continue;
        };
        let [allow, deny, ask, failed] =
            ["allow", "deny", "ask", "failed"].map(|decision| judge.count(decision).to_string());
        rows.push([
            run.task.clone(),
            run.harness.name().into(),
            allow,
            deny,
            ask,
            failed,
            seconds(judge.total_ms()),
            seconds(judge.max_ms()),
            cost(judge.cost_usd(), false),
        ]);
    }
    rows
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

#[cfg(test)]
mod tests {
    use super::super::harness::CacheCall;
    use super::*;

    fn run(harness: Harness, calls: &[(u64, u64, u64)], miss: Option<&str>) -> TaskRun {
        TaskRun {
            task: "t".into(),
            harness,
            passed: true,
            duration_ms: 1_000,
            metrics: Some(Metrics {
                cache_turns: calls
                    .iter()
                    .map(|&(read, written, input)| CacheCall {
                        read,
                        written,
                        input,
                    })
                    .collect(),
                equivalent_input_tokens: Some(1_000.0),
                miss_causes: miss
                    .map(|cause| (cause.to_owned(), 1))
                    .into_iter()
                    .collect(),
                ..Metrics::default()
            }),
            error: None,
            cached: false,
        }
    }

    fn report(runs: Vec<TaskRun>) -> Report {
        Report {
            claude_version: None,
            runs,
            perf: None,
            perf_error: None,
            skipped_unvalidated: Vec::new(),
        }
    }

    #[test]
    fn the_cache_section_gives_the_warm_rate_the_cost_and_the_causes_per_harness() {
        let rendered = render(&report(vec![
            // The first call reads nothing and does not count: 900 read of 1 000 after it.
            run(
                Harness::Tmrw,
                &[(0, 1_000, 0), (900, 100, 0)],
                Some("first_turn"),
            ),
            run(Harness::Claude, &[(0, 500, 0), (500, 0, 500)], None),
        ]));

        assert!(rendered.contains("Prompt cache per call"), "{rendered}");
        let line = |harness: &str| {
            rendered
                .lines()
                .skip_while(|line| !line.starts_with("Prompt cache"))
                .find(|line| line.starts_with(harness))
                .unwrap_or_else(|| panic!("no {harness} line:\n{rendered}"))
                .to_owned()
        };
        let tmrw = line("tmrw");
        assert!(
            tmrw.contains("90%") && tmrw.contains("1000") && tmrw.contains("first_turn x1"),
            "{tmrw}"
        );
        assert!(line("claude").contains("50%"), "{rendered}");
    }

    #[test]
    fn the_judge_section_counts_the_opinions_of_each_run_that_had_any() {
        let stream = r#"{"type":"system","subtype":"judge","decision":"allow","ms":300,"cost_usd":0.001}
{"type":"system","subtype":"judge","decision":"ask","ms":900,"cost_usd":0.002}
{"type":"result","is_error":false,"total_cost_usd":0.5,"usage":{}}"#;
        let mut judged = run(Harness::Tmrw, &[], None);
        judged.task = "judged".into();
        judged.metrics = super::super::harness::parse(stream);
        let rendered = render(&report(vec![judged, run(Harness::Claude, &[], None)]));

        let rows = rendered
            .lines()
            .skip_while(|line| !line.starts_with("Judge of the gray zone"))
            .skip(2)
            .take_while(|line| !line.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1, "{rendered}");
        let cells = rows[0].split_whitespace().collect::<Vec<_>>();
        assert_eq!(
            cells,
            [
                "judged", "tmrw", "1", "0", "1", "0", "1.2s", "0.9s", "$0.003"
            ]
        );
        let quiet = render(&report(vec![run(Harness::Tmrw, &[], None)]));
        assert!(!quiet.contains("Judge of the gray zone"), "{quiet}");
    }

    #[test]
    fn without_per_call_usage_there_is_no_cache_section() {
        let rendered = render(&report(vec![run(Harness::Tmrw, &[], None)]));

        assert!(!rendered.contains("Prompt cache per call"), "{rendered}");
    }
}
