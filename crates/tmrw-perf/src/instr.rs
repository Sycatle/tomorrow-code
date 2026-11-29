//! Retired user-space instructions of this process, the stable CPU metric of the guard.
//!
//! Wall-clock time moves with the CPU frequency (the dev laptop runs `powersave`, and a few ms
//! can vary by more than 3x between two runs), while the instructions a deterministic workload
//! retires do not. The counter is `PERF_COUNT_HW_INSTRUCTIONS` with kernel and hypervisor
//! excluded, so the time spent in syscalls (fsync, page faults) and other processes do not count.
//!
//! The counter is opened with `inherit`: it also counts every thread the process spawns after
//! the counter exists, such as the tokio blocking pool of the load bench. Open it before the
//! runtime does any work, and read it only after the measured phase.
//!
//! It needs `kernel.perf_event_paranoid <= 2` (a process may then count its own user-space
//! events) and a host that exposes the hardware counter; containers and VMs often do not.

use perf_event::events::Hardware;
use perf_event::{Builder, Counter};

/// A running-on-demand counter of retired user-space instructions.
pub struct Instructions(Counter);

impl Instructions {
    /// Opens the counter, stopped.
    ///
    /// # Errors
    /// When `perf_event_open` is refused or unsupported: the message says how to enable it.
    pub fn open() -> Result<Self, String> {
        Builder::new(Hardware::INSTRUCTIONS)
            .observe_self()
            .any_cpu()
            .inherit(true)
            .exclude_kernel(true)
            .exclude_hv(true)
            .build()
            .map(Self)
            .map_err(|error| {
                format!(
                    "cannot count retired instructions ({error}). The guard gates CPU cost on them: \
                     run `sudo sysctl kernel.perf_event_paranoid=2` (or lower) on a host that exposes \
                     the hardware counter; containers and some VMs do not"
                )
            })
    }

    /// Zeroes the counter and starts it.
    ///
    /// # Panics
    /// When the kernel refuses the ioctl on a counter it opened.
    pub fn start(&mut self) {
        self.0.reset().expect("reset the instruction counter");
        self.0.enable().expect("enable the instruction counter");
    }

    /// Stops the counter and returns the instructions retired since [`start`](Self::start).
    ///
    /// # Panics
    /// When the kernel refuses the ioctl or the read on a counter it opened.
    pub fn stop(&mut self) -> u64 {
        self.0.disable().expect("disable the instruction counter");
        self.0.read().expect("read the instruction counter")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_more_instructions_for_more_work() {
        // Where the counter is unavailable (container, paranoid > 2) there is nothing to test.
        let Ok(mut counter) = Instructions::open() else {
            return;
        };
        let mut work = |n: u64| {
            counter.start();
            let sum = (0..n).fold(0_u64, |sum, x| std::hint::black_box(sum.wrapping_add(x)));
            std::hint::black_box(sum);
            counter.stop()
        };
        let small = work(10_000);
        let large = work(1_000_000);
        assert!(small > 0 && large > small * 10, "{small} then {large}");
    }
}
