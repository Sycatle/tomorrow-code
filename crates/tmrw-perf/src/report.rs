//! The perf report, its flattening into comparable metrics, and the comparison with the
//! committed baseline (`bench/baseline/perf.json`).
//!
//! Every metric is "lower is better". Two classes:
//!
//! - gated: retired instructions, memory and allocator counters. They do not depend on the CPU
//!   frequency, so a run fails when one is more than the tolerance (5 % by default) above the
//!   baseline and also above the absolute floor of its unit, which keeps residual jitter from
//!   blocking a merge;
//! - wall-clock (`Ms`, `Ns`): measured, printed and kept in the baseline, but never gated on
//!   growth. Frequency scaling moves a few milliseconds by several times between two runs on a
//!   laptop, so they only fail on their absolute target, and a rise shows as
//!   [`Status::Slower`], for information.
//!
//! A metric that misses its target fails, unless the baseline lists it in `known_misses` with a
//! reason; a waived metric still fails when it regresses.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use tmrw::bench::perf::Perf;

use crate::daemon::DaemonFootprint;
use crate::hot::{Micro, Peak};
use crate::load::Point;
use crate::tui::TuiFootprint;
use crate::web::WebFootprint;

/// Spec target: first input of `tmrw -p`, in ms.
pub const TARGET_START_MS: f64 = 50.0;
/// Spec target: private memory of one more idle session, in KiB.
pub const TARGET_IDLE_KIB: f64 = 10.0 * 1024.0;
/// Spec target: private memory per session at 10,000 turns with 50 active sessions, in KiB.
pub const TARGET_ACTIVE_KIB: f64 = 25.0 * 1024.0;
/// The history length the active-memory target applies to.
pub const TARGET_TURNS: usize = 10_000;
/// Target: what preparing a request on a history holds, as a multiple of the history.
pub const TARGET_PEAK_RATIO: f64 = 1.5;
/// Target: the heap peak of the concurrent turns of a load point, as a multiple of what that many
/// solo turns peak at side by side (`sessions` x `solo_turn_peak_heap_kib`).
pub const TARGET_CONCURRENT_PEAK_RATIO: f64 = 1.5;

/// Spec target (3, memory control): what the terminal screen holds at 10 000 turns, in KiB.
pub const TARGET_TUI_KIB: f64 = 25.0 * 1024.0;
/// Spec target (2-web § 1): what the idle web server adds to the daemon, in KiB.
pub const TARGET_WEB_IDLE_KIB: f64 = 2.0 * 1024.0;
/// Spec target (2-web § 1): what one connected web client costs, in KiB.
pub const TARGET_WEB_CLIENT_KIB: f64 = 256.0;
/// Spec target (2-web § 1): what a client that reads nothing makes the daemon grow, in KiB: its
/// queue is bounded, so the figure stays near zero.
pub const TARGET_WEB_SLOW_KIB: f64 = 1024.0;

/// Format version of the report; the committed baseline must match it.
pub const SCHEMA: u32 = 2;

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
    /// The memory a first request holds, per adapter.
    #[serde(default)]
    pub peaks: Vec<Peak>,
    /// The web server's memory, idle and per client.
    #[serde(default)]
    pub web: Option<WebFootprint>,
    /// The terminal screen's memory after 10 000 turns.
    #[serde(default)]
    pub tui: Option<TuiFootprint>,
    /// The sessions of the real daemon, informational: it never blocks.
    #[serde(default)]
    pub daemon: Option<DaemonFootprint>,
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
    /// Wall-clock milliseconds: frequency-dependent, compared with its target only.
    Ms,
    /// Wall-clock nanoseconds: frequency-dependent, compared with its target only.
    Ns,
    /// Retired user-space instructions: the stable CPU cost.
    Instr,
    /// KiB of memory.
    Kib,
    /// Counts and sizes from the allocator: deterministic.
    Count,
    /// An allocator figure that depends on how threads interleave (the heap peak of concurrent
    /// turns): compared with its target only.
    Interleaved,
}

impl Unit {
    /// Whether the figure is wall-clock time, which CPU frequency scaling moves.
    pub fn is_time(self) -> bool {
        matches!(self, Self::Ms | Self::Ns)
    }

    /// Whether growth over the baseline blocks.
    fn is_gated(self) -> bool {
        !matches!(self, Self::Ms | Self::Ns | Self::Interleaved)
    }

    /// Smallest absolute increase worth failing on.
    fn floor(self) -> f64 {
        match self {
            // Only decides whether a rise is worth showing as `slower`.
            Self::Ms => 1.0,
            Self::Ns => 25.0,
            Self::Kib => 16.0,
            // Deterministic: no floor (spread of 6 runs, see `bench/README.md`).
            Self::Instr | Self::Count | Self::Interleaved => 0.0,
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
            let concurrent_peak_target = point
                .values
                .get("solo_turn_peak_heap_kib")
                .map(|kib| point.sessions as f64 * kib * TARGET_CONCURRENT_PEAK_RATIO / 1024.0);
            for (name, unit, target) in [
                ("idle_rss_kib_per_session", Unit::Kib, idle_target),
                ("active_rss_kib_per_session", Unit::Kib, active_target),
                ("idle_heap_kib_per_session", Unit::Kib, None),
                ("active_heap_kib_per_session", Unit::Kib, None),
                ("solo_first_response_ms", Unit::Ms, None),
                ("solo_turn_ms", Unit::Ms, None),
                ("solo_turn_instr", Unit::Instr, None),
                ("first_response_ms_p50", Unit::Ms, None),
                ("first_response_ms_p95", Unit::Ms, None),
                ("turn_ms_p95", Unit::Ms, None),
                ("turn_instr", Unit::Instr, None),
                ("turn_allocs", Unit::Count, None),
                ("turn_alloc_mib", Unit::Count, None),
                // In KiB, but without the floor of `Unit::Kib`: 16 KiB would be +60 % here.
                ("solo_turn_peak_heap_kib", Unit::Count, None),
                (
                    "turn_peak_heap_mib",
                    Unit::Interleaved,
                    concurrent_peak_target,
                ),
            ] {
                if let Some(&value) = point.values.get(name) {
                    push(id(name), value, unit, target);
                }
            }
        }
        for micro in &self.micro {
            push(format!("micro.{}.ns", micro.name), micro.ns, Unit::Ns, None);
            push(
                format!("micro.{}.instr", micro.name),
                micro.instr as f64,
                Unit::Instr,
                None,
            );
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
        if let Some(web) = &self.web {
            push(
                "web.idle_server_kib".into(),
                web.idle_server_kib,
                Unit::Kib,
                Some(TARGET_WEB_IDLE_KIB),
            );
            push(
                "web.client_kib".into(),
                web.client_kib,
                Unit::Kib,
                Some(TARGET_WEB_CLIENT_KIB),
            );
            push(
                "web.slow_growth_kib".into(),
                web.slow_growth_kib,
                Unit::Kib,
                Some(TARGET_WEB_SLOW_KIB),
            );
            push(
                "web.resync_missed".into(),
                1.0 - web.resynced,
                Unit::Count,
                Some(0.0),
            );
        }
        if let Some(tui) = &self.tui {
            push(
                "tui.growth_kib".into(),
                tui.growth_kib,
                Unit::Kib,
                Some(TARGET_TUI_KIB),
            );
        }
        for peak in &self.peaks {
            push(
                format!("peak.{}.ratio", peak.name),
                peak.ratio(),
                Unit::Count,
                Some(TARGET_PEAK_RATIO),
            );
            push(
                format!("peak.{}.bytes", peak.name),
                peak.peak_bytes as f64,
                Unit::Count,
                None,
            );
        }
        out
    }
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
    /// A gated metric more than the tolerance above the baseline.
    Regressed,
    /// A wall-clock metric more than the tolerance above the baseline: information only.
    Slower,
    /// Not in the baseline: nothing to compare to.
    New,
    /// A gated metric more than the tolerance below the baseline: refresh it.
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

/// Compares the metrics of a run with a baseline report; `tolerance` is the allowed growth of
/// the gated metrics, in percent.
pub fn compare(current: &[Metric], baseline: &Report, tolerance: f64) -> Vec<Row> {
    let before = baseline.metrics();
    current
        .iter()
        .map(|metric| {
            let base = before
                .iter()
                .find(|base| base.id == metric.id)
                .map(|base| base.value);
            let floor = metric.unit.floor();
            let grew = base.is_some_and(|base| {
                metric.value > base * (1.0 + tolerance / 100.0) && metric.value - base > floor
            });
            let shrank = base.is_some_and(|base| {
                metric.value < base * (1.0 - tolerance / 100.0) && base - metric.value > floor
            });
            let gated = metric.unit.is_gated();
            let missed = metric.target.is_some_and(|target| metric.value > target);
            let waived = baseline.known_misses.contains_key(&metric.id);
            let status = if missed {
                match (waived, grew && gated) {
                    (false, _) => Status::Missed,
                    // A waiver does not hide growth.
                    (true, true) => Status::Regressed,
                    (true, false) => Status::Waived,
                }
            } else if base.is_none() {
                Status::New
            } else if grew {
                if gated {
                    Status::Regressed
                } else if metric.unit.is_time() {
                    Status::Slower
                } else {
                    Status::Ok
                }
            } else if shrank && gated {
                Status::Improved
            } else {
                Status::Ok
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
        Status::Improved | Status::New | Status::Slower => 2,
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
                Status::Slower => "slower (wall-clock, info)",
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
    if let Some(web) = &report.web {
        let _ = writeln!(
            out,
            "web server: {:.0} KiB idle, {:.0} KiB per client, {:.0} KiB for a slow client cut, resync {} (targets {} KiB, {} KiB, {} KiB)",
            web.idle_server_kib,
            web.client_kib,
            web.slow_growth_kib,
            if web.resynced >= 1.0 {
                "sent"
            } else {
                "MISSING"
            },
            TARGET_WEB_IDLE_KIB,
            TARGET_WEB_CLIENT_KIB,
            TARGET_WEB_SLOW_KIB
        );
    }
    if let Some(tui) = &report.tui {
        let _ = writeln!(
            out,
            "terminal screen: {:.0} KiB at 10 000 turns (target {} KiB)",
            tui.growth_kib, TARGET_TUI_KIB
        );
    }
    if let Some(daemon) = &report.daemon {
        let _ = writeln!(
            out,
            "daemon: {} sessions at rest, {:.0} KiB per session (worker {:.0} KiB, daemon growth {:.0} KiB; target {} KiB, informational)",
            daemon.sessions,
            daemon.per_session_kib,
            daemon.worker_kib,
            daemon.daemon_kib,
            TARGET_IDLE_KIB
        );
    }
    let _ = writeln!(
        out,
        "\nMemory per session (RssAnon growth / sessions), by turns of history:"
    );
    let _ = writeln!(
        out,
        "{:>7} {:>11} {:>11} {:>11} {:>10} {:>11} {:>11} {:>11} {:>11}",
        "turns",
        "history KiB",
        "idle KiB",
        "active KiB",
        "KiB/turn",
        "solo 1st ms",
        "burst 1st p95",
        "solo Minstr",
        "burst Minstr"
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
            "{:>7} {:>11.0} {:>11.0} {:>11.0} {:>10.2} {:>11.1} {:>11.1} {:>11.1} {:>11.1}  {}",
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
            value(point, "solo_turn_instr") / 1e6,
            value(point, "turn_instr") / 1e6,
            "#".repeat((active / widest * 40.0).round() as usize)
        );
    }
    out.push_str(&render_hot(&report.micro, &report.peaks));
    out
}

/// The hot paths and the memory of a first request, as tables.
pub fn render_hot(micro: &[Micro], peaks: &[Peak]) -> String {
    let mut out = String::from("\nHot paths:\n");
    for micro in micro {
        let _ = writeln!(
            out,
            "{:<34} {:>12.0} ns {:>12} instr {:>8} allocs {:>10} bytes",
            micro.name, micro.ns, micro.instr, micro.allocs, micro.bytes
        );
    }
    let _ = writeln!(
        out,
        "\nFirst request on a history (target {TARGET_PEAK_RATIO}x the history):"
    );
    for peak in peaks {
        let _ = writeln!(
            out,
            "{:<34} {:>12} history bytes {:>12} peak bytes {:>6.2}x",
            peak.name,
            peak.history_bytes,
            peak.peak_bytes,
            peak.ratio()
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(value: f64) -> Report {
        Report {
            schema: SCHEMA,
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
                instr: value as u64,
                allocs: value as u64,
                bytes: 0,
            }],
            peaks: Vec::new(),
            web: None,
            tui: None,
            daemon: None,
            not_measurable: Vec::new(),
            known_misses: BTreeMap::new(),
        }
    }

    const TOLERANCE: f64 = 5.0;

    fn status(rows: &[Row], id: &str) -> Status {
        rows.iter()
            .find(|row| row.metric.id == id)
            .map(|row| row.status)
            .expect("the metric exists")
    }

    #[test]
    fn instructions_memory_and_allocations_are_gated_at_five_percent() {
        let baseline = report(1000.0);
        let rows = compare(&report(1049.0).metrics(), &baseline, TOLERANCE);
        for id in [
            "micro.case.instr",
            "micro.case.allocs",
            "first_input.private_kib",
        ] {
            assert_eq!(status(&rows, id), Status::Ok, "{id}");
        }
        let rows = compare(&report(1060.0).metrics(), &baseline, TOLERANCE);
        for id in [
            "micro.case.instr",
            "micro.case.allocs",
            "first_input.private_kib",
        ] {
            assert_eq!(status(&rows, id), Status::Regressed, "{id}");
        }
        let rows = compare(&report(900.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "micro.case.instr"), Status::Improved);
        // 10 KiB more is 100 % of 10 KiB but under the 16 KiB floor: jitter, not a regression.
        let rows = compare(&report(20.0).metrics(), &report(10.0), TOLERANCE);
        assert_eq!(status(&rows, "first_input.private_kib"), Status::Ok);
    }

    #[test]
    fn wall_clock_never_fails_on_growth() {
        let baseline = report(10.0);
        let rows = compare(&report(40.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "micro.case.ns"), Status::Slower);
        assert_eq!(status(&rows, "first_input.median_start_ms"), Status::Slower);
        // The instructions, memory and allocations of the same report are untouched by that rule.
        assert_eq!(status(&rows, "micro.case.allocs"), Status::Regressed);
        assert!(
            !rows
                .iter()
                .filter(|row| row.metric.unit.is_time())
                .any(Row::fails)
        );
        // Under the floor of its unit, a rise is not even shown.
        let rows = compare(&report(20.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "micro.case.ns"), Status::Ok);
    }

    fn with_peaks(solo_kib: f64, concurrent_mib: f64) -> Report {
        let mut report = report(10.0);
        report.load = vec![Point {
            sessions: 50,
            turns: 0,
            history_kib: 0.0,
            values: BTreeMap::from([
                ("solo_turn_peak_heap_kib".into(), solo_kib),
                ("turn_peak_heap_mib".into(), concurrent_mib),
            ]),
        }];
        report
    }

    #[test]
    fn the_solo_peak_is_gated_at_five_percent_and_the_concurrent_one_by_its_target() {
        // 50 sessions x 26 KiB x 1.5 = 1.90 MiB.
        let baseline = with_peaks(26.0, 1.0);
        let rows = compare(&with_peaks(27.5, 1.5).metrics(), &baseline, TOLERANCE);
        assert_eq!(
            status(&rows, "load.0.solo_turn_peak_heap_kib"),
            Status::Regressed
        );
        assert_eq!(status(&rows, "load.0.turn_peak_heap_mib"), Status::Ok);
        let rows = compare(&with_peaks(26.0, 2.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "load.0.solo_turn_peak_heap_kib"), Status::Ok);
        assert_eq!(status(&rows, "load.0.turn_peak_heap_mib"), Status::Missed);
    }

    #[test]
    fn a_missed_target_blocks_unless_the_baseline_waives_it() {
        let mut baseline = report(60.0);
        let rows = compare(&report(60.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "first_input.median_start_ms"), Status::Missed);
        assert!(rows.iter().any(Row::fails));

        for id in ["first_input.median_start_ms", "first_input.private_kib"] {
            baseline.known_misses.insert(id.into(), "known".into());
        }
        let rows = compare(&report(60.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "first_input.median_start_ms"), Status::Waived);
        // A waiver does not hide growth of a gated metric.
        let mut worse = report(60.0);
        worse.first_input.as_mut().expect("first input").private_kib = Some(20_000);
        baseline
            .first_input
            .as_mut()
            .expect("first input")
            .private_kib = Some(11_000);
        let rows = compare(&worse.metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "first_input.private_kib"), Status::Regressed);
        // A waived wall-clock miss stays waived: only its target counts.
        let rows = compare(&report(90.0).metrics(), &baseline, TOLERANCE);
        assert_eq!(status(&rows, "first_input.median_start_ms"), Status::Waived);
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let series = [4.0, 1.0, 3.0, 2.0];
        assert_eq!(crate::load::percentile(&series, 50), 2.0);
        assert_eq!(crate::load::percentile(&series, 100), 4.0);
        assert_eq!(crate::load::percentile(&[], 50), 0.0);
    }
}
