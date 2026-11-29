//! First-input time and anonymous memory of the `tmrw` binary, shown by `tmrw bench` and reused
//! by the `tmrw-perf` guard (`bench/perf.sh`), which makes the targets block.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

pub const TARGET_START_MS: f64 = 50.0;
pub const TARGET_RSS_KIB: u64 = 10 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct Perf {
    /// Spawn to first input, first run.
    pub cold_start_ms: f64,
    pub median_start_ms: f64,
    /// Peak resident set (`VmHWM`) when the process waits for its first input. It counts the
    /// pages of the binary, which every session shares: shown for information only.
    pub peak_rss_kib: Option<u64>,
    /// Anonymous memory (`RssAnon`) then: what one more session costs, the measure of the
    /// 10 MB target (spec 1, 50 concurrent sessions).
    pub private_kib: Option<u64>,
    pub runs: usize,
}

impl Perf {
    pub fn start_over_target(&self) -> bool {
        self.cold_start_ms > TARGET_START_MS
    }

    pub fn rss_over_target(&self) -> bool {
        self.private_kib.is_some_and(|kib| kib > TARGET_RSS_KIB)
    }
}

/// Starts `<bin> -p` with a piped stdin that stays open: it blocks reading its prompt, which is
/// the first moment a user could type. The time to get there and the memory held then are the
/// proxies for the targets of ADR 0013. Linux only (`/proc`).
pub fn measure(bin: &str, runs: usize) -> Result<Perf, String> {
    let mut times = Vec::new();
    let mut peak = None;
    let mut private = None;
    for _ in 0..runs.max(1) {
        let (time, memory) = once(bin)?;
        times.push(time);
        peak = peak.max(memory.peak);
        private = private.max(memory.private);
    }
    let cold_start_ms = times[0];
    times.sort_by(f64::total_cmp);
    Ok(Perf {
        cold_start_ms,
        median_start_ms: times[times.len() / 2],
        peak_rss_kib: peak,
        private_kib: private,
        runs: times.len(),
    })
}

struct Memory {
    peak: Option<u64>,
    private: Option<u64>,
}

fn once(bin: &str) -> Result<(f64, Memory), String> {
    let data = tempfile::tempdir().map_err(|error| error.to_string())?;
    let started = Instant::now();
    // `spawn` returns once the exec succeeded, so the clock does not include the fork.
    let mut child = Command::new(bin)
        .arg("-p")
        .env("XDG_DATA_HOME", data.path())
        .env("XDG_STATE_HOME", data.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot start {bin}: {error}"))?;
    let pid = child.id();
    let result = loop {
        if state(pid).is_some_and(|state| state == 'S') {
            let memory = Memory {
                peak: status_kib(pid, "VmHWM:"),
                private: status_kib(pid, "RssAnon:"),
            };
            break Ok((started.elapsed().as_secs_f64() * 1000.0, memory));
        }
        if started.elapsed() > Duration::from_secs(5) || child.try_wait().ok().flatten().is_some() {
            break Err(format!("{bin} never waited for its first input"));
        }
        std::thread::sleep(Duration::from_micros(200));
    };
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// The process state letter of `/proc/<pid>/stat`, read after the last `)` of the command name.
fn state(pid: u32) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.trim_start().chars().next()
}

fn status_kib(pid: u32, field: &str) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix(field))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The tests start system binaries, never a script written on the spot: exec-ing a file
    // another thread just closed fails with ETXTBSY when a concurrent fork still holds its write
    // descriptor. `sh -p` reads its commands from the piped stdin, so it waits like `tmrw -p`;
    // `false -p` exits at once.
    #[test]
    fn measures_a_process_waiting_on_stdin() {
        let perf = measure("/bin/sh", 3).unwrap();
        assert_eq!(perf.runs, 3);
        assert!(perf.cold_start_ms > 0.0 && perf.median_start_ms > 0.0);
        assert!(perf.peak_rss_kib.is_some_and(|kib| kib > 0));
        assert!(perf.private_kib.is_some_and(|kib| kib > 0));
    }

    #[test]
    fn a_process_that_exits_at_once_is_an_error() {
        assert!(measure("/bin/false", 1).is_err());
    }

    #[test]
    fn targets_flag_overruns() {
        let perf = |ms, kib| Perf {
            cold_start_ms: ms,
            median_start_ms: ms,
            peak_rss_kib: Some(kib + 8 * 1024),
            private_kib: Some(kib),
            runs: 1,
        };
        assert!(!perf(49.0, 10 * 1024).start_over_target());
        assert!(perf(51.0, 10 * 1024).start_over_target());
        assert!(!perf(1.0, 10 * 1024).rss_over_target());
        assert!(perf(1.0, 10 * 1024 + 1).rss_over_target());
    }
}
