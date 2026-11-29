//! The perf report, its flattening into comparable metrics, and the comparison with the
//! committed baseline (`bench/baseline/perf.json`).
//!
//! Every metric is "lower is better". A run fails when a metric misses its target, unless the
//! baseline lists it in `known_misses` with a reason, or when it is more than the tolerance
//! above the baseline (5 % by default) and also above the absolute floor of its unit, which keeps
//! sub-millisecond jitter from blocking a merge.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use tmrw::bench::perf::Perf;

use crate::hot::Micro;
use crate::load::Point;

/// Spec target: first input of `tmrw -p`, in ms.
pub const TARGET_START_MS: f64 = 50.0;
/// Spec target: private memory of one more idle session, in KiB.
pub const TARGET_IDLE_KIB: f64 = 10.0 * 1024.0;
/// Spec target: private memory per session at 10,000 turns with 50 active sessions, in KiB.
pub const TARGET_ACTIVE_KIB: f64 = 25.0 * 1024.0;
/// The history length the active-memory target applies to.
pub const TARGET_TURNS: usize = 10_000;

/// A full measurement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    /// Format version of this file.
    pub schema: u32,
    /// Where and how it was measured.
    pub meta: Meta,
    /// The `tmrw -p` process at its first input, when measured.
    pub first_input: Option<FirstInput>,
    /// One entry per history length.
    pub load: Vec<Point>,
    /// The hot-path micro-benches.
    pub micro: Vec<Micro>,
    /// What the current architecture cannot measure yet, and why.
    #[serde(default)]
    pub not_measurable: Vec<String>,
    /// Metric id to reason: targets the baseline knows are missed and waives until a later lot
    /// fixes them. A regression of such a metric still fails.
    #[serde(default)]
    pub known_misses: BTreeMap<String, String>,
}

/// Conditions of a measurement.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    /// Short commit the binary was built from.
    pub commit: String,
    /// `/proc/loadavg` at the end of the measurement: the 1, 5 and 15 minute averages.
    pub load_average: [f64; 3],
    /// Logical CPUs.
    pub cpus: usize,
    /// Sessions of every load point.
    pub sessions: usize,
    /// Runs the medians are taken over.
    pub runs: usize,
}

/// `tmrw -p` waiting for its first input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirstInput {
    /// Spawn to first input, first run, ms.
    pub cold_start_ms: f64,
    /// Median over the runs, ms: the figure the guard compares.
    pub median_start_ms: f64,
    /// Anonymous memory (`RssAnon`) then, KiB.
    pub private_kib: Option<u64>,
    /// Runs the median is taken over.
    pub runs: usize,
}

impl From<&Perf> for FirstInput {
    fn from(perf: &Perf) -> Self {
        Self {
            cold_start_ms: perf.cold_start_ms,
            median_start_ms: perf.median_start_ms,
            private_kib: perf.private_kib,
            runs: perf.runs,
        }
    }
}

/// How a metric is compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Wall-clock milliseconds: noisy, own tolerance.
    Ms,
    /// Wall-clock nanoseconds: noisy, own tolerance.
    Ns,
    /// KiB of memory.
    Kib,
    /// Counts and sizes from the allocator: deterministic.
    Count,
}

impl Unit {
    /// Whether the figure is wall-clock time, which noise inflates.
    pub fn is_time(self) -> bool {
        matches!(self, Self::Ms | Self::Ns)
    }

    /// Smallest absolute increase worth failing on.
    fn floor(self) -> f64 {
        match self {
            Self::Ms => 0.5,
            Self::Ns => 25.0,
            Self::Kib => 16.0,
            Self::Count => 0.0,
        }
    }
}

/// One comparable number.
#[derive(Debug, Clone)]
pub struct Metric {
    /// Stable id: `first_input.median_start_ms`, `load.10000.active_rss_kib_per_session`,
    /// `micro.prepare/100_turns.ns`.
    pub id: String,
    /// The measured value.
    pub value: f64,
    /// Its unit.
    pub unit: Unit,
    /// The spec target, when it has one.
    pub target: Option<f64>,
}

impl Report {
    /// Every metric the guard compares.
    pub fn metrics(&self) -> Vec<Metric> {
        let mut out = Vec::new();
        let mut push = |id: String, value: f64, unit, target| {
            out.push(Metric {
                id,
                value,
                unit,
                target,
            });
        };
        if let Some(first) = &self.first_input {
            push(
                "first_input.median_start_ms".into(),
                first.median_start_ms,
                Unit::Ms,
                Some(TARGET_START_MS),
            );
            if let Some(kib) = first.private_kib {
                push(
                    "first_input.private_kib".into(),
                    kib as f64,
                    Unit::Kib,
                    Some(TARGET_IDLE_KIB),
                );
            }
        }
        for point in &self.load {
            let id = |name: &str| format!("load.{}.{name}", point.turns);
            let idle_target = (point.turns == 0).then_some(TARGET_IDLE_KIB);
            let active_target = (point.turns == TARGET_TURNS).then_some(TARGET_ACTIVE_KIB);
            for (name, unit, target) in [
                ("idle_rss_kib_per_session", Unit::Kib, idle_target),
                ("active_rss_kib_per_session", Unit::Kib, active_target),
                ("idle_heap_kib_per_session", Unit::Kib, None),
                ("active_heap_kib_per_session", Unit::Kib, None),
                ("solo_first_response_ms", Unit::Ms, None),
                ("solo_turn_ms", Unit::Ms, None),
                ("first_response_ms_p50", Unit::Ms, None),
                ("first_response_ms_p95", Unit::Ms, None),
                ("turn_ms_p95", Unit::Ms, None),
                ("turn_allocs", Unit::Count, None),
                ("turn_alloc_mib", Unit::Count, None),
                ("turn_peak_heap_mib", Unit::Count, None),
            ] {
                if let Some(&value) = point.values.get(name) {
                    push(id(name), value, unit, target);
                }
            }
        }
        for micro in &self.micro {
            push(format!("micro.{}.ns", micro.name), micro.ns, Unit::Ns, None);
            push(
                format!("micro.{}.allocs", micro.name),
                micro.allocs as f64,
                Unit::Count,
                None,
            );
            push(
                format!("micro.{}.bytes", micro.name),
                micro.bytes as f64,
                Unit::Count,
                None,
            );
        }
        out
    }
}

/// Merges a second measurement into the first: noise only adds time, so a time metric keeps its
/// smaller value; deterministic and memory metrics keep the first.
pub fn keep_best(metrics: &mut [Metric], other: &[Metric]) {
    for metric in metrics.iter_mut().filter(|metric| metric.unit.is_time()) {
        if let Some(again) = other.iter().find(|again| again.id == metric.id) {
            metric.value = metric.value.min(again.value);
        }
    }
}

/// Allowed growth over the baseline, in percent.
#[derive(Debug, Clone, Copy)]
pub struct Tolerance {
    /// Memory, allocator counters.
    pub deterministic_pct: f64,
    /// Wall-clock time.
    pub time_pct: f64,
}

/// What one metric looks like against its baseline and target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Within tolerance, target met.
    Ok,
    /// Target missed but waived by `known_misses`.
    Waived,
    /// Target missed.
    Missed,
    /// More than the tolerance above the baseline.
    Regressed,
    /// Not in the baseline: nothing to compare to.
    New,
    /// More than the tolerance below the baseline: refresh it.
    Improved,
}

/// One line of the comparison.
#[derive(Debug, Clone)]
pub struct Row {
    /// The metric.
    pub metric: Metric,
    /// Its baseline value.
    pub baseline: Option<f64>,
    /// Its verdict.
    pub status: Status,
}

impl Row {
    /// Whether this line blocks the merge.
    pub fn fails(&self) -> bool {
        matches!(self.status, Status::Missed | Status::Regressed)
    }
}

/// Compares the metrics of a run with a baseline report.
pub fn compare(current: &[Metric], baseline: &Report, tolerance: Tolerance) -> Vec<Row> {
    let before = baseline.metrics();
    current
        .iter()
        .map(|metric| {
            let base = before
                .iter()
                .find(|base| base.id == metric.id)
                .map(|base| base.value);
            let allowed = if metric.unit.is_time() {
                tolerance.time_pct
            } else {
                tolerance.deterministic_pct
            };
            let missed = metric.target.is_some_and(|target| metric.value > target);
            let status = if missed && baseline.known_misses.contains_key(&metric.id) {
                Status::Waived
            } else if missed {
                Status::Missed
            } else {
                match base {
                    None => Status::New,
                    Some(base)
                        if metric.value > base * (1.0 + allowed / 100.0)
                            && metric.value - base > metric.unit.floor() =>
                    {
                        Status::Regressed
                    }
                    Some(base)
                        if metric.value < base * (1.0 - allowed / 100.0)
                            && base - metric.value > metric.unit.floor() =>
                    {
                        Status::Improved
                    }
                    Some(_) => Status::Ok,
                }
            };
            // A waived metric must still not regress against its own baseline.
            let status = match (status, base) {
                (Status::Waived, Some(base))
                    if metric.value > base * (1.0 + allowed / 100.0)
                        && metric.value - base > metric.unit.floor() =>
                {
                    Status::Regressed
                }
                (status, _) => status,
            };
            Row {
                metric: metric.clone(),
                baseline: base,
                status,
            }
        })
        .collect()
}

/// The comparison as a table, the lines that need attention first.
pub fn render_rows(rows: &[Row]) -> String {
    let mut out = String::new();
    let mut sorted: Vec<&Row> = rows.iter().collect();
    sorted.sort_by_key(|row| match row.status {
        Status::Missed | Status::Regressed => 0,
        Status::Waived => 1,
        Status::Improved | Status::New => 2,
        Status::Ok => 3,
    });
    let _ = writeln!(
        out,
        "{:<58} {:>12} {:>12} {:>8} {:>10}  status",
        "metric", "baseline", "now", "delta", "target"
    );
    for row in sorted {
        let delta = row
            .baseline
            .filter(|base| *base > 0.0)
            .map_or_else(String::new, |base| {
                format!("{:+.1}%", (row.metric.value / base - 1.0) * 100.0)
            });
        let _ = writeln!(
            out,
            "{:<58} {:>12} {:>12} {:>8} {:>10}  {}",
            row.metric.id,
            row.baseline.map_or_else(String::new, number),
            number(row.metric.value),
            delta,
            row.metric.target.map_or_else(String::new, number),
            match row.status {
                Status::Ok => "ok",
                Status::Waived => "WAIVED (known miss)",
                Status::Missed => "MISSED",
                Status::Regressed => "REGRESSED",
                Status::New => "new",
                Status::Improved => "improved",
            }
        );
    }
    out
}

fn number(value: f64) -> String {
    if value >= 100.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// The human summary of a run: conditions, first input, and the memory-per-turn curve.
pub fn render_summary(report: &Report) -> String {
    let mut out = String::new();
    let meta = &report.meta;
    let _ = writeln!(
        out,
        "commit {}, {} CPUs, load average {:.2} {:.2} {:.2}, {} sessions, median of {} runs",
        meta.commit,
        meta.cpus,
        meta.load_average[0],
        meta.load_average[1],
        meta.load_average[2],
        meta.sessions,
        meta.runs
    );
    if let Some(first) = &report.first_input {
        let _ = writeln!(
            out,
            "tmrw -p at first input: {:.1} ms median ({:.1} ms cold), {} KiB anonymous (targets {} ms, {} KiB)",
            first.median_start_ms,
            first.cold_start_ms,
            first
                .private_kib
                .map_or_else(|| "?".into(), |kib| kib.to_string()),
            TARGET_START_MS,
            TARGET_IDLE_KIB
        );
    }
    let _ = writeln!(
        out,
        "\nMemory per session (RssAnon growth / sessions), by turns of history:"
    );
    let _ = writeln!(
        out,
        "{:>7} {:>11} {:>11} {:>11} {:>10} {:>11} {:>11}",
        "turns",
        "history KiB",
        "idle KiB",
        "active KiB",
        "KiB/turn",
        "solo 1st ms",
        "burst 1st p95"
    );
    let value = |point: &Point, name: &str| point.values.get(name).copied().unwrap_or(0.0);
    let widest = report
        .load
        .iter()
        .map(|point| value(point, "active_rss_kib_per_session"))
        .fold(1.0, f64::max);
    for point in &report.load {
        let active = value(point, "active_rss_kib_per_session");
        let _ = writeln!(
            out,
            "{:>7} {:>11.0} {:>11.0} {:>11.0} {:>10.2} {:>11.1} {:>11.1}  {}",
            point.turns,
            point.history_kib,
            value(point, "idle_rss_kib_per_session"),
            active,
            if point.turns == 0 {
                0.0
            } else {
                active / point.turns as f64
            },
            value(point, "solo_first_response_ms"),
            value(point, "first_response_ms_p95"),
            "#".repeat((active / widest * 40.0).round() as usize)
        );
    }
    let _ = writeln!(out, "\nHot paths:");
    for micro in &report.micro {
        let _ = writeln!(
            out,
            "{:<28} {:>12.0} ns {:>8} allocs {:>10} bytes",
            micro.name, micro.ns, micro.allocs, micro.bytes
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(value: f64) -> Report {
        Report {
            schema: 1,
            meta: Meta {
                commit: "test".into(),
                load_average: [0.0; 3],
                cpus: 1,
                sessions: 1,
                runs: 1,
            },
            first_input: Some(FirstInput {
                cold_start_ms: value,
                median_start_ms: value,
                private_kib: Some(value as u64),
                runs: 1,
            }),
            load: Vec::new(),
            micro: vec![Micro {
                name: "case".into(),
                ns: value,
                allocs: value as u64,
                bytes: 0,
            }],
            not_measurable: Vec::new(),
            known_misses: BTreeMap::new(),
        }
    }

    const TOLERANCE: Tolerance = Tolerance {
        deterministic_pct: 5.0,
        time_pct: 5.0,
    };

    fn status(rows: &[Row], id: &str) -> Status {
        rows.iter()
            .find(|row| row.metric.id == id)
            .map(|row| row.status)
            .expect("the metric exists")
    }

    #[test]
    fn five_percent_and_the_floor_decide_a_regression() {
        let baseline = report(1000.0);
        let rows = compare(&report(1049.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "micro.case.allocs"), Status::Ok);
        let rows = compare(&report(1060.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "micro.case.allocs"), Status::Regressed);
        assert_eq!(status(&rows, "micro.case.ns"), Status::Regressed);
        // 10 ns more is 100 % of 10 ns but under the 25 ns floor: jitter, not a regression.
        let rows = compare(&report(20.0).metrics(), &report(10.0), TOLERANCE);
        assert_eq!(status(&rows, "micro.case.ns"), Status::Ok);
    }

    #[test]
    fn a_missed_target_blocks_unless_the_baseline_waives_it() {
        let mut baseline = report(60.0);
        let rows = compare(&report(60.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "first_input.median_start_ms"), Status::Missed);
        assert!(rows.iter().any(Row::fails));

        baseline
            .known_misses
            .insert("first_input.median_start_ms".into(), "known".into());
        let rows = compare(&report(60.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "first_input.median_start_ms"), Status::Waived);
        // A waiver does not hide growth.
        let rows = compare(&report(70.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(
            status(&rows, "first_input.median_start_ms"),
            Status::Regressed
        );
    }

    #[test]
    fn a_retry_keeps_the_fastest_time_and_the_first_deterministic_value() {
        let mut first = report(100.0).metrics();
        keep_best(&mut first, &report(80.0).metrics());
        let value = |id: &str| first.iter().find(|metric| metric.id == id).map(|m| m.value);
        assert_eq!(value("micro.case.ns"), Some(80.0));
        assert_eq!(value("micro.case.allocs"), Some(100.0));
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let series = [4.0, 1.0, 3.0, 2.0];
        assert_eq!(crate::load::percentile(&series, 50), 2.0);
        assert_eq!(crate::load::percentile(&series, 100), 4.0);
        assert_eq!(crate::load::percentile(&[], 50), 0.0);
    }
}
